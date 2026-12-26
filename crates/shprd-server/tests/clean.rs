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
        self.worker_with(None)
    }

    /// The agent programs' history, as they would keep it under this fixture's
    /// home (the harness definitions are the real ones).
    fn history(&self) -> shprd_server::history::HarnessHistory {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/harness");
        shprd_server::history::HarnessHistory {
            specs: shprd_agents::spec::load_dir(&dir).expect("the harness definitions load"),
            roots: shprd_agents::transcript::Roots::at(&self.home),
            quiet: std::time::Duration::ZERO,
        }
    }

    /// Writes Claude's history for `folder`, as Claude Code keeps it.
    fn claude_history(&self, folder: &Path) -> PathBuf {
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
            folder,
        );
        let dir = self.home.join(".claude/projects").join(slug);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("s.jsonl"),
            format!("{{\"cwd\":{:?}}}\n", folder.display().to_string()),
        )
        .expect("write");
        dir
    }

    fn pass_with_history(&self) {
        self.worker_with(Some(self.history()))
            .tick()
            .expect("the pass runs");
    }

    fn worker_with(&self, history: Option<shprd_server::history::HarnessHistory>) -> Worker {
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
            fix_clash: None,
            review: None,
            close_reviewer: Some(close_reviewer),
            switch_reviewers: None,
            probe_stuck: None,
            close_worker: Some(close),
            sweep_asks: None,
            actor: Actor::Engine,
            after_write: None,
            hub: Hub::new(),
            news: None,
            free_space: None,
            history,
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

    // The host answers and sees the window: it is closed, and the task is
    // cleaned in the same pass (or soon after, as the fake host settles).
    mux.failing_call("list_agents", Some(0), "answers again");
    worker.tick().expect("the pass after the host answers");
    assert_eq!(fixture.closed.load(Ordering::SeqCst), 1);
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

    // A window is still open: the pass closes it and removes the worktree (dirty,
    // with its build output) in that same pass, archiving and deleting the branch.
    fixture.windows.live.lock().unwrap().insert("T1".into());
    fixture.pass();
    assert_eq!(
        fixture.closed.load(Ordering::SeqCst),
        1,
        "the window is closed"
    );
    assert!(
        !path.exists(),
        "an open window does not keep a landed task's worktree"
    );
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

fn removed_history(fixture: &Fixture) -> Vec<(String, Option<String>)> {
    fixture
        .events()
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::Resource {
                action: ResourceAction::Removed,
                kind: ResourceKind::HarnessHistory,
                name,
                task,
            } => Some((name, task)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_landed_or_dropped_tasks_agent_history_goes_with_its_worktree_and_nothing_else() {
    let fixture = Fixture::new();
    let (landed, _) = fixture.task("T1");
    let (dropped, _) = fixture.task("T2");
    let (working, _) = fixture.task("T3");
    fixture.land("T1");
    fixture.drop_task("T2");
    let landed_history = fixture.claude_history(&landed);
    let dropped_history = fixture.claude_history(&dropped);
    let working_history = fixture.claude_history(&working);
    // The coordinator's folder and the person's own project are never a task's.
    let coordinator = fixture.claude_history(&fixture.repo);
    let own = fixture.claude_history(Path::new("/Users/someone/projects/own"));
    // A child folder of the landed task's worktree is not the worktree.
    let child = fixture.claude_history(&landed.join("crates"));

    for _ in 0..3 {
        fixture.pass_with_history();
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    assert!(!landed_history.exists(), "the landed task's history goes");
    assert!(!dropped_history.exists(), "the dropped task's history goes");
    assert!(working_history.exists(), "a working task's stays");
    assert!(coordinator.exists(), "the coordinator's stays");
    assert!(own.exists(), "the person's own project's stays");
    assert!(child.exists(), "only the exact folder goes");
    let removed = removed_history(&fixture);
    assert_eq!(removed.len(), 2, "{removed:?}");
    assert!(
        removed
            .iter()
            .any(|(name, task)| name.starts_with("claude: ") && task.as_deref() == Some("T1"))
    );
    assert!(
        removed
            .iter()
            .any(|(_, task)| task.as_deref() == Some("T2"))
    );
}

#[test]
fn a_session_written_a_moment_ago_is_left_until_it_has_been_quiet() {
    let fixture = Fixture::new();
    let (path, _) = fixture.task("T1");
    fixture.land("T1");
    let history = fixture.claude_history(&path);
    let mut waiting = fixture.history();
    waiting.quiet = std::time::Duration::from_secs(3600);
    for _ in 0..3 {
        fixture
            .worker_with(Some(waiting.clone()))
            .tick()
            .expect("the pass runs");
    }
    assert!(history.exists(), "a session that may still be open is left");
    assert!(removed_history(&fixture).is_empty());
    // Once it has been quiet long enough, the next pass deletes it.
    fixture.passes_until("the history is gone", |_| {
        fixture.pass_with_history();
        !history.exists()
    });
}

#[test]
fn with_clear_history_off_agent_history_stays() {
    let fixture = Fixture::new();
    fixture.settings("version = 1\n[tasks]\nclear_history = false\n");
    let (path, _) = fixture.task("T1");
    fixture.land("T1");
    let history = fixture.claude_history(&path);
    for _ in 0..3 {
        fixture.pass_with_history();
    }
    assert!(history.exists());
    assert!(removed_history(&fixture).is_empty());
}

#[test]
fn clear_history_does_not_wait_for_auto_clean() {
    let fixture = Fixture::new();
    fixture.settings("version = 1\n[tasks]\nauto_clean = false\nclear_history = true\n");
    let (path, _) = fixture.task("T1");
    fixture.land("T1");
    let history = fixture.claude_history(&path);
    fixture.passes_until("the history is gone", |_| {
        fixture.pass_with_history();
        !history.exists()
    });
    assert!(path.exists(), "the worktree stays: auto_clean is off");
}

#[test]
fn a_decided_reviews_history_goes_on_a_pass_whichever_verb_recorded_it() {
    let fixture = Fixture::new();
    let (_path, _) = fixture.task("T1");
    let layout = Layout::from_settings(&fixture.home, &fixture.repo);
    let packet = layout.reviews_root().join("r1").join("T1-a1");
    std::fs::create_dir_all(&packet).expect("mkdir");
    let mine = fixture.claude_history(&packet);
    fixture.append(
        Actor::Agent {
            id: "claude".into(),
        },
        EventKind::Reported {
            task: "T1".into(),
            attempt: 1,
            status: shprd_core::event::ReportStatus::Completed,
            summary: "done".into(),
            tests: vec![],
            checks: vec![],
            changed_paths: vec![],
            commit: None,
            skills_used: vec![],
            proofs: vec![],
        },
    );
    fixture.append(
        Actor::Engine,
        EventKind::ReviewRequested {
            task: "T1".into(),
            attempt: 1,
            reviewer: "codex".into(),
            degraded: false,
            note: None,
            head: None,
        },
    );
    for _ in 0..2 {
        fixture.pass_with_history();
    }
    assert!(mine.exists(), "an undecided review's history stays");
    fixture.append(
        Actor::Engine,
        EventKind::GatePassed {
            task: "T1".into(),
            attempt: 1,
            gate: "review".into(),
            findings: vec![],
            source: None,
        },
    );
    fixture.passes_until("the reviewer's history is gone", |_| {
        fixture.pass_with_history();
        !mine.exists()
    });
}

#[test]
fn a_closed_runs_history_waiting_at_first_is_swept_later_and_a_later_archive_is_found() {
    let fixture = Fixture::new();
    let (landed, _) = fixture.task("T1");
    fixture.land("T1");
    let old = fixture.claude_history(&landed);
    std::fs::create_dir_all(fixture.repo.join(".shprd/runs")).expect("mkdir");
    std::fs::copy(
        fixture.log_path(),
        fixture.repo.join(".shprd/runs/r1.jsonl"),
    )
    .expect("copy the ledger");
    std::fs::remove_file(fixture.log_path()).expect("rm");
    fixture.append(
        Actor::Engine,
        EventKind::RunStarted {
            run_id: "r2".into(),
            repo: fixture.repo.display().to_string(),
            base_branch: "main".into(),
            integration_branch: "integration/m2".into(),
        },
    );
    // The first pass finds it too fresh: it is not marked swept.
    let mut waiting = fixture.history();
    waiting.quiet = std::time::Duration::from_secs(3600);
    fixture
        .worker_with(Some(waiting))
        .tick()
        .expect("the pass runs");
    assert!(old.exists());
    let state_dir = shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None));
    let done = shprd_server::history::Done::read(&state_dir, &fixture.repo);
    assert!(
        done.runs.is_empty(),
        "a waiting folder keeps the ledger open"
    );
    // Quiet now: a later pass deletes it.
    fixture.passes_until("the history is gone", |_| {
        fixture.pass_with_history();
        !old.exists()
    });
    let done = shprd_server::history::Done::read(&state_dir, &fixture.repo);
    assert!(done.runs.contains("r1.jsonl"));
    // A ledger archived after that pass is found by a later one.
    let (second, _) = fixture.task("T9");
    fixture.land("T9");
    let late = fixture.claude_history(&second);
    std::fs::copy(
        fixture.log_path(),
        fixture.repo.join(".shprd/runs/r2.jsonl"),
    )
    .expect("copy the ledger");
    std::fs::remove_file(fixture.log_path()).expect("rm");
    fixture.append(
        Actor::Engine,
        EventKind::RunStarted {
            run_id: "r3".into(),
            repo: fixture.repo.display().to_string(),
            base_branch: "main".into(),
            integration_branch: "integration/m3".into(),
        },
    );
    fixture.passes_until("the later run's history is gone", |_| {
        fixture.pass_with_history();
        !late.exists()
    });
}

#[test]
fn the_sweep_clears_history_left_by_tasks_of_closed_runs_and_only_theirs() {
    let fixture = Fixture::new();
    let (landed, _) = fixture.task("T1");
    let (working, _) = fixture.task("T2");
    fixture.land("T1");
    let old = fixture.claude_history(&landed);
    let keep = fixture.claude_history(&working);
    // The run is over and its ledger is kept under .shprd/runs; the open
    // ledger now holds a fresh run that knows none of these tasks.
    std::fs::create_dir_all(fixture.repo.join(".shprd/runs")).expect("mkdir");
    std::fs::copy(
        fixture.log_path(),
        fixture.repo.join(".shprd/runs/r1.jsonl"),
    )
    .expect("copy the ledger");
    std::fs::remove_file(fixture.log_path()).expect("rm");
    fixture.append(
        Actor::Engine,
        EventKind::RunStarted {
            run_id: "r2".into(),
            repo: fixture.repo.display().to_string(),
            base_branch: "main".into(),
            integration_branch: "integration/m2".into(),
        },
    );
    let layout = Layout::from_settings(&fixture.home, &fixture.repo);
    let folders = shprd_server::history::sweep_folders(
        &layout,
        &fixture.repo,
        "repo",
        &fixture.state(),
        &BTreeSet::new(),
        &BTreeSet::new(),
    );
    assert!(folders.iter().all(|swept| swept.task.is_none()));
    assert!(folders.iter().any(|swept| swept.folder == landed));
    assert!(!folders.iter().any(|swept| swept.folder == working));

    // One pass does the sweep, once; a second finds it done.
    fixture.pass_with_history();
    assert!(
        !old.exists(),
        "the closed run's finished task's history goes"
    );
    assert!(keep.exists());
    let done = shprd_server::history::Done::read(
        &shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None)),
        &fixture.repo,
    );
    assert!(!done.runs.is_empty(), "the swept ledger is remembered");
}

#[test]
fn a_reviewers_history_goes_when_its_verdict_is_recorded() {
    // The verdict path is the same deletion, aimed at the packet folder of one
    // attempt: it reaches the packet and its copy, and no other attempt's.
    let fixture = Fixture::new();
    let layout = Layout::from_settings(&fixture.home, &fixture.repo);
    let packet = layout.reviews_root().join("r1").join("T1-a1");
    let other = layout.reviews_root().join("r1").join("T1-a2");
    std::fs::create_dir_all(&packet).expect("mkdir");
    std::fs::create_dir_all(&other).expect("mkdir");
    let mine = fixture.claude_history(&packet);
    let theirs = fixture.claude_history(&other);
    let folders = shprd_git::history::review_folders(&layout, "repo", "r1", "T1", 1);
    assert!(folders.contains(&packet));
    let pass = fixture.history().clear(
        &layout,
        "repo",
        &folders
            .into_iter()
            .map(|folder| (None, folder))
            .collect::<Vec<_>>(),
    );
    assert_eq!(pass.cleared.len(), 1);
    assert!(!mine.exists());
    assert!(theirs.exists());
}
