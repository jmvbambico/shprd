//! The engine's own cleanup of finished tasks: a pass that finds a landed or
//! dropped task with nothing running removes its worktree and branch, closes
//! what is left of its windows, and never touches a task that is still working.
//! Real git, a scripted log, no network and no terminal.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use shprd_core::ask::AskKind;
use shprd_core::config::Config;
use shprd_core::event::{Actor, Event, EventKind, LandOutcome, ResourceAction, ResourceKind};
use shprd_core::log::{EventLog, SystemClock};
use shprd_core::state::{RunState, Task, TaskStatus};
use shprd_core::tick::PrFacts;
use shprd_git::forge::{Forge, ForgeError, Pr, PrStatus};
use shprd_git::worktree::Layout;
use shprd_server::Worker;
use shprd_server::hub::Hub;
use shprd_server::tick::{FactsSource, SharedForge};
use tempfile::TempDir;

/// A forge that answers nothing: a cleanup pass never asks it.
#[derive(Debug)]
struct NoForge;

impl Forge for NoForge {
    fn find_open(&self, _head: &str) -> Result<Option<Pr>, ForgeError> {
        Ok(None)
    }
    fn create(&self, _: &str, _: &str, _: &str, _: &Path) -> Result<Pr, ForgeError> {
        Err(ForgeError::Failed {
            args: vec![],
            code: Some(1),
            stderr: String::new(),
        })
    }
    fn edit_body(&self, _: u64, _: &Path) -> Result<(), ForgeError> {
        Ok(())
    }
    fn status(&self, _: u64) -> Result<PrStatus, ForgeError> {
        Err(ForgeError::Failed {
            args: vec![],
            code: Some(1),
            stderr: String::new(),
        })
    }
    fn merge(&self, _: u64, _: &str) -> Result<(), ForgeError> {
        Err(ForgeError::Failed {
            args: vec![],
            code: Some(1),
            stderr: String::new(),
        })
    }
}

/// Which tasks the host says have a window open; a test changes it between passes.
#[derive(Default)]
struct Windows {
    live: Mutex<BTreeSet<String>>,
}

impl FactsSource for Windows {
    fn pr(&self, _task: &Task, _state: &RunState) -> Option<PrFacts> {
        None
    }
    fn live(&self, _state: &RunState) -> BTreeSet<String> {
        self.live.lock().unwrap().clone()
    }
}

/// A real repository with run `r1` in its log and shprd's home beside it.
struct Fixture {
    _temp: TempDir,
    repo: PathBuf,
    home: PathBuf,
    windows: Arc<Windows>,
    closed: Arc<AtomicUsize>,
    reviewers_closed: Arc<Mutex<Vec<(String, u32)>>>,
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t.invalid"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

impl Fixture {
    fn new() -> Fixture {
        let temp = TempDir::new().expect("temp dir");
        // `canonicalize`: macOS's /var is a link and git reports the real path.
        let base = temp.path().canonicalize().expect("canonical temp");
        let repo = base.join("repo");
        let home = base.join("home");
        std::fs::create_dir_all(repo.join(".shprd")).expect("mkdir");
        std::fs::create_dir_all(&home).expect("mkdir home");
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a").expect("write");
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let fixture = Fixture {
            _temp: temp,
            repo,
            home,
            windows: Arc::new(Windows::default()),
            closed: Arc::new(AtomicUsize::new(0)),
            reviewers_closed: Arc::new(Mutex::new(Vec::new())),
        };
        fixture.append(
            Actor::Engine,
            EventKind::RunStarted {
                run_id: "r1".into(),
                repo: fixture.repo.display().to_string(),
                base_branch: "main".into(),
                integration_branch: "integration/m1".into(),
            },
        );
        fixture
    }

    fn log_path(&self) -> PathBuf {
        self.repo.join(".shprd").join("events.jsonl")
    }

    fn append(&self, actor: Actor, kind: EventKind) {
        let mut log = EventLog::open(&self.log_path()).expect("open the log");
        log.append(actor, kind, &SystemClock).expect("append");
    }

    fn events(&self) -> Vec<Event> {
        EventLog::read_all(&self.log_path())
            .expect("read the log")
            .events
    }

    fn state(&self) -> RunState {
        RunState::fold(&self.events()).expect("the log folds")
    }

    fn settings(&self, text: &str) {
        let dir = self.home.join(".config").join("shprd");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("settings.toml"), text).expect("write");
    }

    /// Adds task `id` with a real worktree (made dirty, with build output) and
    /// branch, recorded in the ledger the way a spawn records them.
    fn task(&self, id: &str) -> (PathBuf, String) {
        let layout = Layout::default_for_home(&self.home);
        let path = layout.path("repo", "r1", id);
        let branch = format!("shprd/r1/{id}");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        git(
            &self.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                &path.display().to_string(),
            ],
        );
        // Ignored build output: spent, so it never holds a removal back. (An
        // untracked file that is not ignored is work, and is kept: see
        // `a_dropped_task_with_an_untracked_file_is_kept`.)
        let exclude = self.repo.join(".git/info/exclude");
        std::fs::create_dir_all(exclude.parent().expect("parent")).expect("mkdir");
        std::fs::write(&exclude, "target/\n").expect("exclude");
        std::fs::create_dir_all(path.join("target/debug")).expect("mkdir");
        std::fs::write(path.join("target/debug/out"), "bin").expect("write");
        self.append(
            Actor::Engine,
            EventKind::TaskAdded {
                task: id.into(),
                title: id.into(),
                scope: vec!["a.txt".into()],
                acceptance: vec!["works".into()],
                tags: vec![],
                skills: vec![],
                deps: vec![],
            },
        );
        self.append(
            Actor::Engine,
            EventKind::Spawned {
                task: id.into(),
                attempt: 1,
                agent: "claude".into(),
                model: None,
                worktree: path.display().to_string(),
                branch: branch.clone(),
            },
        );
        for (kind, name) in [
            (ResourceKind::Worktree, path.display().to_string()),
            (ResourceKind::Branch, branch.clone()),
        ] {
            self.append(
                Actor::Engine,
                EventKind::Resource {
                    action: ResourceAction::Created,
                    kind,
                    name,
                    task: Some(id.into()),
                },
            );
        }
        (path, branch)
    }

    fn land(&self, id: &str) {
        self.append(
            Actor::Engine,
            EventKind::TaskLanded {
                task: id.into(),
                base: "main".into(),
                head: "abc".into(),
                number: Some(1),
                outcome: LandOutcome::Merged,
            },
        );
    }

    fn drop_task(&self, id: &str) {
        self.append(
            Actor::Human,
            EventKind::TaskDropped {
                task: id.into(),
                reason: "changed my mind".into(),
            },
        );
    }

    fn worker(&self) -> Worker {
        let closed = Arc::clone(&self.closed);
        let forge: SharedForge = Arc::new(NoForge);
        let start: shprd_server::Starter = Arc::new(|_: &Path, _: &str| Ok(String::new()));
        let close: shprd_server::WorkerCloser = Arc::new(move |_: &Path, _: &str| {
            closed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let seen = Arc::clone(&self.reviewers_closed);
        let close_reviewer: shprd_server::ReviewCloser =
            Arc::new(move |_: &Path, task: &str, attempt: u32| {
                seen.lock().unwrap().push((task.to_string(), attempt));
                Ok(())
            });
        Worker {
            repo: self.repo.clone(),
            home: self.home.clone(),
            state_dir: shprd_server::state_dir(&shprd_server::state_home(&self.home, None)),
            config: Config::default(),
            facts: self.windows.clone(),
            fallback: None,
            forge,
            local: false,
            start,
            review: None,
            close_reviewer: Some(close_reviewer),
            switch_reviewers: None,
            close_worker: Some(close),
            sweep_asks: None,
            actor: Actor::Engine,
            after_write: None,
            hub: Hub::new(),
            news: None,
            free_space: None,
        }
    }

    fn pass(&self) {
        self.worker().tick().expect("the pass runs");
    }

    /// Runs passes until `done` holds. A pass that finds the run's lock still
    /// held skips its cleanup and tries again on the next pass (a git child that
    /// another test thread forked can keep a just-released lock for a moment
    /// under load), so a test waits for the effect rather than counting passes.
    fn passes_until(&self, what: &str, done: impl Fn(&Fixture) -> bool) {
        for _ in 0..200 {
            self.pass();
            if done(self) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        panic!("never reached: {what}");
    }

    /// The most passes in a row any failing step has now failed.
    fn failed_passes(&self) -> u32 {
        let dir = shprd_server::state_dir(&shprd_server::state_home(&self.home, None));
        shprd_server::clean::CleanFailures::read(&dir, &self.repo)
            .failures
            .iter()
            .map(|failure| failure.passes)
            .max()
            .unwrap_or(0)
    }

    fn branch_exists(&self, branch: &str) -> bool {
        let out = Command::new("git")
            .current_dir(&self.repo)
            .args(["branch", "--list", branch])
            .output()
            .expect("git");
        !String::from_utf8_lossy(&out.stdout).trim().is_empty()
    }

    fn archive_refs(&self) -> String {
        let out = Command::new("git")
            .current_dir(&self.repo)
            .args(["for-each-ref", "refs/shprd/archive"])
            .output()
            .expect("git");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn cards(&self) -> Vec<String> {
        self.state()
            .escalations
            .iter()
            .cloned()
            .map(|escalation| escalation.body)
            .collect()
    }
}

#[test]
fn a_landed_task_with_a_reviewer_window_has_it_closed() {
    let fixture = Fixture::new();
    fixture.task("T1");
    fixture.land("T1");
    fixture.windows.live.lock().unwrap().insert("T1".into());
    fixture.pass();
    assert!(
        fixture
            .reviewers_closed
            .lock()
            .unwrap()
            .iter()
            .any(|(task, _)| task == "T1"),
        "the reviewer's window is closed with the worker's"
    );
}

/// A facts source whose host is the scripted fake multiplexer: the windows are
/// real agents there, and a scripted `list_agents` failure is a host nobody
/// could ask.
struct MuxWindows(Arc<shprd_mux::fake::FakeMux>);

impl FactsSource for MuxWindows {
    fn pr(&self, _task: &Task, _state: &RunState) -> Option<PrFacts> {
        None
    }
    fn live(&self, state: &RunState) -> BTreeSet<String> {
        self.live_checked(state).unwrap_or_default()
    }
    fn live_checked(&self, _state: &RunState) -> Option<BTreeSet<String>> {
        use shprd_mux::Host;
        let agents = self.0.list_agents().ok()?;
        Some(
            agents
                .into_iter()
                .filter(|agent| agent.live)
                .filter_map(|agent| agent.task)
                .collect(),
        )
    }
}

#[test]
fn a_host_that_cannot_be_asked_holds_the_clean_until_it_answers_and_the_windows_close() {
    use shprd_mux::Host;
    let fixture = Fixture::new();
    let (path, branch) = fixture.task("T1");
    fixture.land("T1");
    let mux = Arc::new(shprd_mux::fake::FakeMux::default());
    let space = mux.add_space("shprd test", Path::new("/tmp"));
    let window = mux
        .spawn_agent(&shprd_mux::AgentLaunch {
            space: &space,
            title: "worker",
            argv: &["sh".to_string()],
            env: &[],
            cwd: Path::new("/tmp"),
            role: shprd_mux::AgentRole::Worker,
            task: Some("T1"),
            program: "sh",
            parent: None,
        })
        .expect("the fake host starts a worker");
    let mut worker = fixture.worker();
    worker.facts = Arc::new(MuxWindows(Arc::clone(&mux)));

    // The host cannot be asked and the window is open: an unknown host read as
    // "nothing running" would remove the worktree under it.
    mux.failing_call("list_agents", None, "the host does not answer");
    for _ in 0..3 {
        worker.tick().expect("the pass runs");
    }
    assert!(path.exists(), "nothing is removed on a host nobody asked");
    assert!(fixture.branch_exists(&branch));
    assert_eq!(fixture.closed.load(Ordering::SeqCst), 0, "no window closed");

    // The host answers and sees the window: it is closed, the files stay.
    mux.failing_call("list_agents", Some(0), "answers again");
    worker.tick().expect("the pass after the host answers");
    assert_eq!(fixture.closed.load(Ordering::SeqCst), 1);
    assert!(path.exists(), "nothing is removed under an open window");

    // The window is gone: the second pass after it cleans the task.
    mux.close_tab(&window.id).expect("the window closes");
    for _ in 0..200 {
        worker.tick().expect("the pass runs");
        if !path.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(!path.exists(), "the worktree is cleaned");
    assert!(!fixture.branch_exists(&branch));
}

#[test]
fn a_landed_task_is_cleaned_once_its_windows_have_closed() {
    let fixture = Fixture::new();
    let (path, branch) = fixture.task("T1");
    fixture.land("T1");
    assert_eq!(fixture.state().tasks["T1"].status, TaskStatus::Integrated);

    // A window is still open: the pass closes it and leaves the files alone.
    fixture.windows.live.lock().unwrap().insert("T1".into());
    fixture.pass();
    assert_eq!(
        fixture.closed.load(Ordering::SeqCst),
        1,
        "the window is closed"
    );
    assert!(path.exists(), "nothing is removed under an open window");

    // Gone: the next pass removes the worktree (dirty, with its build output),
    // archives and deletes the branch.
    fixture.windows.live.lock().unwrap().clear();
    fixture.passes_until("the worktree is removed", |_| !path.exists());
    assert!(!fixture.branch_exists(&branch), "the branch is deleted");
    assert!(
        fixture.archive_refs().contains("refs/shprd/archive/r1/T1"),
        "the branch was archived first: {}",
        fixture.archive_refs()
    );
    let removed: Vec<_> = fixture
        .events()
        .into_iter()
        .filter(|event| {
            matches!(
                event.kind,
                EventKind::Resource {
                    action: ResourceAction::Removed,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(removed.len(), 2, "the removals are in the ledger");
    assert!(fixture.cards().is_empty(), "a clean pass raises no card");
}

#[test]
fn a_dropped_task_is_cleaned_too() {
    let fixture = Fixture::new();
    let (path, branch) = fixture.task("T1");
    fixture.drop_task("T1");
    fixture.passes_until("the worktree is removed", |_| !path.exists());
    assert!(!fixture.branch_exists(&branch));
}

#[test]
fn a_dropped_task_with_an_untracked_file_is_kept() {
    let fixture = Fixture::new();
    let (path, branch) = fixture.task("T1");
    std::fs::write(path.join("notes.txt"), "mine").expect("write");
    fixture.drop_task("T1");
    for _ in 0..3 {
        fixture.pass();
    }
    assert!(
        path.join("notes.txt").exists(),
        "the untracked file survives"
    );
    assert!(fixture.branch_exists(&branch));
}

#[test]
fn a_working_task_and_one_with_an_open_card_are_never_touched() {
    let fixture = Fixture::new();
    let (working, working_branch) = fixture.task("T1");
    let (asked, asked_branch) = fixture.task("T2");
    fixture.drop_task("T2");
    fixture.append(
        Actor::Engine,
        EventKind::AskRaised {
            task: "T2".into(),
            ask: "q1".into(),
            ask_kind: AskKind::Question,
            text: "keep it?".into(),
            options: vec![],
            created_at_ms: u64::MAX / 4,
            expires_at_ms: None,
        },
    );
    for _ in 0..3 {
        fixture.pass();
    }
    assert!(working.exists() && fixture.branch_exists(&working_branch));
    assert!(asked.exists() && fixture.branch_exists(&asked_branch));
    assert_eq!(fixture.closed.load(Ordering::SeqCst), 0);
}

#[test]
fn a_failed_removal_is_retried_and_then_carded_once() {
    let fixture = Fixture::new();
    let (path, _branch) = fixture.task("T1");
    fixture.drop_task("T1");
    // A folder nothing can be deleted from: git and the filesystem both refuse.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o555)).expect("chmod");

    fixture.passes_until("two failures", |f| f.failed_passes() >= 2);
    assert!(fixture.cards().is_empty(), "two failures are only retried");
    fixture.passes_until("three failures", |f| f.failed_passes() >= 3);
    let cards = fixture.cards();
    assert_eq!(cards.len(), 1, "the third failure is one card: {cards:?}");
    assert!(
        cards[0].contains(&path.display().to_string()),
        "the card names the path: {}",
        cards[0]
    );
    assert!(cards[0].contains("Git said"), "{}", cards[0]);
    // A run-wide card, so it is the coordinator's and no task row reads For you.
    assert!(
        fixture
            .state()
            .escalations
            .iter()
            .all(|escalation| escalation.task.is_none())
    );
    fixture.passes_until("a fourth failure", |f| f.failed_passes() >= 4);
    assert_eq!(fixture.cards().len(), 1, "it is not raised again");
    assert!(path.exists(), "still there, and still tried");

    // Git deletes its admin folder before it fails, so what is left is a folder
    // with a dangling `.git`: git cannot say whether it holds untracked work, so
    // even once the path is writable again the janitor keeps it, and the card
    // stands for the person to clear by hand.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let before = fixture.failed_passes();
    fixture.passes_until("another failure", |f| f.failed_passes() > before);
    assert!(path.exists(), "an uninspectable folder is kept");
    assert_eq!(fixture.cards().len(), 1, "and it is still one card");
}

#[test]
fn with_auto_clean_off_nothing_is_touched() {
    let fixture = Fixture::new();
    fixture.settings("version = 1\n[tasks]\nauto_clean = false\n");
    let (path, branch) = fixture.task("T1");
    fixture.land("T1");
    fixture.windows.live.lock().unwrap().insert("T2".into());
    fixture.pass();
    fixture.pass();
    assert!(path.exists() && fixture.branch_exists(&branch));
    assert_eq!(fixture.closed.load(Ordering::SeqCst), 0);
}
