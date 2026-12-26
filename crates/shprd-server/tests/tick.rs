//! The tick's executor: one pass runs its steps, a failing step is recorded and
//! never stops the others, and two passes never overlap.
//!
//! The facts are scripted here — a fake forge's answers and a fake host's live
//! agents — so nothing touches a network, a terminal or an agent CLI. The start
//! is a closure that appends the `Spawned` event a real spawn would, so the
//! ledger the pass writes is the ledger the CLI writes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shprd_core::config::{Config, Land};
use shprd_core::event::{Actor, CheckReport, Event, EventKind, ReportStatus, ReviewSource};
use shprd_core::log::{Clock, EventLog, SystemClock};
use shprd_core::state::RunState;
use shprd_core::tick::PrFacts;
use shprd_git::forge::{FakeForge, Forge, ForgeError, Pr, PrLook, PrStatus};
use shprd_server::Worker;
use shprd_server::hub::Hub;
use shprd_server::tick::{self, FactsSource, FallbackSource, SharedForge};
use shprd_watch::fallback::{AgentFacts, Handover, Role};
use shprd_watch::records::{Cut, ErrorKind};
use tempfile::TempDir;

/// A repository whose log is a fixture, and the states it is advanced through.
struct Fixture {
    /// Keeps the temp directory alive.
    _temp: TempDir,
    /// The repository the run lives in.
    repo: PathBuf,
    /// The home shprd's own files go under.
    home: PathBuf,
}

impl Fixture {
    /// The folder this repository's review packets live under.
    fn reviews(&self) -> std::path::PathBuf {
        shprd_git::worktree::Layout::from_settings(&self.home, &self.repo).reviews_root()
    }

    /// A repository holding `events` as its run log, with the run's branches
    /// seeded in git (all at one commit).
    ///
    /// The protected-path check reads git, and holds a landing it cannot read.
    fn new(events: Vec<Event>) -> Fixture {
        let fixture = Fixture::plain(events);
        let repo = &fixture.repo;
        git_in(repo, &["init", "-b", "main"]);
        git_in(repo, &["commit", "--allow-empty", "-m", "start"]);
        for branch in ["integration/m8", "shprd/r1/A", "shprd/r1/B", "shprd/r1/T1"] {
            git_in(repo, &["branch", branch]);
        }
        fixture
    }

    /// A repository holding `events` as its run log and no git history, for a
    /// test that builds its own.
    fn plain(events: Vec<Event>) -> Fixture {
        let temp = TempDir::new().expect("temp dir");
        let repo = temp.path().join("repo");
        let home = temp.path().join("home");
        std::fs::create_dir_all(repo.join(".shprd")).expect("mkdir .shprd");
        std::fs::create_dir_all(&home).expect("mkdir the home");
        let path = repo.join(".shprd").join("events.jsonl");
        let mut log = EventLog::open(&path).expect("open the log");
        let clock = SystemClock;
        for event in events {
            log.append(event.actor, event.kind, &clock)
                .expect("append the fixture");
        }
        Fixture {
            _temp: temp,
            repo,
            home,
        }
    }

    /// Writes the person's settings file: a named reviewer, as M9.3 stores it.
    fn settings(&self, text: &str) {
        let dir = self.home.join(".config").join("shprd");
        std::fs::create_dir_all(&dir).expect("mkdir the settings dir");
        std::fs::write(dir.join("settings.toml"), text).expect("write the settings");
    }

    /// Every event in the log, oldest first.
    fn events(&self) -> Vec<Event> {
        let path = self.repo.join(".shprd").join("events.jsonl");
        EventLog::read_all(&path).expect("read the log").events
    }

    /// The folded state.
    fn state(&self) -> RunState {
        RunState::fold(&self.events()).expect("the log folds")
    }

    /// A worker over this fixture, with `facts`, `config` and `start`.
    fn worker(
        &self,
        facts: Arc<dyn FactsSource>,
        forge: SharedForge,
        config: Config,
        start: shprd_server::Starter,
    ) -> Worker {
        Worker {
            repo: self.repo.clone(),
            home: self.home.clone(),
            state_dir: shprd_server::state_dir(&shprd_server::state_home(&self.home, None)),
            config,
            facts,
            fallback: None,
            forge,
            local: false,
            start,
            fix_clash: None,
            review: None,
            close_reviewer: None,
            switch_reviewers: None,
            probe_stuck: None,
            close_worker: None,
            sweep_asks: None,
            actor: Actor::Engine,
            after_write: None,
            hub: Hub::new(),
            news: None,
            free_space: None,
            history: None,
        }
    }
}

/// A facts source that answers exactly what a test scripted.
#[derive(Default)]
struct Scripted {
    /// What the forge says, by task.
    prs: BTreeMap<String, PrFacts>,
    /// Which tasks have an agent running.
    live: BTreeSet<String>,
}

impl FactsSource for Scripted {
    fn pr(&self, task: &shprd_core::state::Task, _state: &RunState) -> Option<PrFacts> {
        self.prs.get(&task.id).cloned()
    }

    fn live(&self, _state: &RunState) -> BTreeSet<String> {
        self.live.clone()
    }
}

/// A forge that answers nothing: a pass that only starts tasks never asks it.
#[derive(Debug)]
struct NoForge;

impl Forge for NoForge {
    fn find_open(&self, _head: &str) -> Result<Option<Pr>, ForgeError> {
        Ok(None)
    }

    fn create(
        &self,
        _base: &str,
        _head: &str,
        _title: &str,
        _body_file: &Path,
    ) -> Result<Pr, ForgeError> {
        Err(ForgeError::Failed {
            args: vec![String::from("create")],
            code: Some(1),
            stderr: String::from("this test never opens a pull request"),
        })
    }

    fn edit_body(&self, _number: u64, _body_file: &Path) -> Result<(), ForgeError> {
        Ok(())
    }

    fn status(&self, _number: u64) -> Result<PrStatus, ForgeError> {
        Err(ForgeError::Failed {
            args: vec![String::from("status")],
            code: Some(1),
            stderr: String::from("this test never asks"),
        })
    }

    fn merge(&self, _number: u64, _head_sha: &str) -> Result<(), ForgeError> {
        Err(ForgeError::Failed {
            args: vec![String::from("merge")],
            code: Some(1),
            stderr: String::from("this test never merges"),
        })
    }
}

/// An in-memory forge a test scripts, safe to share across threads.
#[derive(Debug, Default)]
struct SharedFake {
    /// The one scripted forge, behind a lock.
    inner: Mutex<FakeForge>,
}

impl SharedFake {
    /// A forge with `prs` open, each at `status`.
    fn new(prs: Vec<(Pr, PrStatus)>) -> Self {
        let forge = FakeForge::new();
        for (pr, status) in prs {
            let number = pr.number;
            forge.add_open(pr);
            forge.set_status(number, status);
        }
        Self {
            inner: Mutex::new(forge),
        }
    }

    /// Every call the forge recorded.
    fn calls(&self) -> Vec<String> {
        match self.inner.lock() {
            Ok(forge) => forge.calls(),
            Err(poisoned) => poisoned.into_inner().calls(),
        }
    }

    /// Runs `f` against the scripted forge.
    fn with<T>(&self, f: impl FnOnce(&FakeForge) -> T) -> T {
        match self.inner.lock() {
            Ok(forge) => f(&forge),
            Err(poisoned) => f(&poisoned.into_inner()),
        }
    }
}

impl Forge for SharedFake {
    fn newest(&self, head: &str) -> Result<Option<PrLook>, ForgeError> {
        self.with(|forge| forge.newest(head))
    }

    fn find_open(&self, head: &str) -> Result<Option<Pr>, ForgeError> {
        self.with(|forge| forge.find_open(head))
    }

    fn create(
        &self,
        base: &str,
        head: &str,
        title: &str,
        body_file: &Path,
    ) -> Result<Pr, ForgeError> {
        self.with(|forge| forge.create(base, head, title, body_file))
    }

    fn edit_body(&self, number: u64, body_file: &Path) -> Result<(), ForgeError> {
        self.with(|forge| forge.edit_body(number, body_file))
    }

    fn status(&self, number: u64) -> Result<PrStatus, ForgeError> {
        self.with(|forge| forge.status(number))
    }

    fn merge(&self, number: u64, head_sha: &str) -> Result<(), ForgeError> {
        self.with(|forge| forge.merge(number, head_sha))
    }

    fn mergeable(&self, number: u64) -> Result<Option<bool>, ForgeError> {
        self.with(|forge| forge.mergeable(number))
    }

    fn failing_checks(&self, number: u64) -> Result<Vec<String>, ForgeError> {
        self.with(|forge| forge.failing_checks(number))
    }

    fn failure_log(&self, number: u64, check: &str) -> Result<String, ForgeError> {
        self.with(|forge| forge.failure_log(number, check))
    }

    fn failure_link(&self, number: u64, check: &str) -> Result<Option<String>, ForgeError> {
        self.with(|forge| forge.failure_link(number, check))
    }

    fn rerun_cancelled(&self, number: u64) -> Result<Vec<String>, ForgeError> {
        self.with(|forge| forge.rerun_cancelled(number))
    }

    fn close(&self, number: u64, comment: &str) -> Result<(), ForgeError> {
        self.with(|forge| forge.close(number, comment))
    }
}

/// A scripted forge that follows the branch it is told was pushed, as a real
/// forge does: after the push its pull request shows the new head, with no
/// verdict yet. The scripted forge cannot see a git push, so it is told the
/// commit here.
struct FollowsPush {
    /// The forge whose answers every call goes to.
    inner: Arc<SharedFake>,
    /// The pull request the branch's push replaced the head of.
    number: u64,
    /// The commit the push left on the branch.
    pushed: String,
}

impl FollowsPush {
    /// The same scripted pull request, back to no verdict at the pushed head.
    fn at_the_pushed_head(&self) {
        self.inner.with(|f| {
            f.set_status(
                self.number,
                PrStatus {
                    approved: false,
                    checks_passed: None,
                    merged: false,
                    head_sha: self.pushed.clone(),
                    checks_detail: Default::default(),
                },
            );
        });
    }
}

impl Forge for FollowsPush {
    fn find_open(&self, head: &str) -> Result<Option<Pr>, ForgeError> {
        self.inner.find_open(head)
    }

    fn newest(&self, head: &str) -> Result<Option<PrLook>, ForgeError> {
        self.inner.newest(head)
    }

    /// The landing tells the forge its branch was pushed: from here the pull
    /// request is at the pushed commit.
    fn invalidate(&self, _head: &str) {
        self.at_the_pushed_head();
    }

    fn create(
        &self,
        base: &str,
        head: &str,
        title: &str,
        body_file: &Path,
    ) -> Result<Pr, ForgeError> {
        self.inner.create(base, head, title, body_file)
    }

    fn edit_body(&self, number: u64, body_file: &Path) -> Result<(), ForgeError> {
        self.inner.edit_body(number, body_file)
    }

    fn status(&self, number: u64) -> Result<PrStatus, ForgeError> {
        self.inner.status(number)
    }

    fn merge(&self, number: u64, head_sha: &str) -> Result<(), ForgeError> {
        self.inner.merge(number, head_sha)
    }

    fn mergeable(&self, number: u64) -> Result<Option<bool>, ForgeError> {
        self.inner.mergeable(number)
    }

    fn failing_checks(&self, number: u64) -> Result<Vec<String>, ForgeError> {
        self.inner.failing_checks(number)
    }

    fn close(&self, number: u64, comment: &str) -> Result<(), ForgeError> {
        self.inner.close(number, comment)
    }
}

/// An event with `kind` at position `seq`.
fn ev(seq: u64, kind: EventKind) -> Event {
    Event {
        seq,
        at_ms: seq * 1000,
        actor: Actor::Engine,
        kind,
    }
}

/// The log's first event: run `r1` cut from `main`.
fn started() -> Event {
    ev(
        1,
        EventKind::RunStarted {
            run_id: String::from("r1"),
            repo: String::from("/repo"),
            base_branch: String::from("main"),
            integration_branch: String::from("integration/m8"),
        },
    )
}

/// A task added at `seq`, waiting on nothing.
fn added(seq: u64, id: &str) -> Event {
    ev(
        seq,
        EventKind::TaskAdded {
            task: id.to_string(),
            title: format!("task {id}"),
            scope: vec![format!("task-{id}.txt")],
            acceptance: vec![String::from("it works")],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        },
    )
}

/// Task `id` driven from added to ready to land, with one passing check and an
/// independent, engine-recorded review.
fn ready_task(
    seq: u64,
    id: &str,
    commit: &str,
    worktree: &str,
    branch: &str,
    number: u64,
) -> Vec<Event> {
    vec![
        added(seq, id),
        ev(
            seq + 1,
            EventKind::Spawned {
                task: id.to_string(),
                attempt: 1,
                agent: String::from("claude"),
                model: None,
                worktree: worktree.to_string(),
                branch: branch.to_string(),
            },
        ),
        ev(
            seq + 2,
            EventKind::Reported {
                task: id.to_string(),
                attempt: 1,
                status: ReportStatus::Completed,
                summary: String::from("done"),
                tests: Vec::new(),
                checks: vec![CheckReport {
                    gate: String::from("tests"),
                    command: String::from("cargo test"),
                    exit_code: Some(0),
                    output_tail: String::new(),
                    pre_existing: None,
                }],
                changed_paths: Vec::new(),
                commit: Some(commit.to_string()),
                skills_used: Vec::new(),
                proofs: Vec::new(),
            },
        ),
        ev(
            seq + 3,
            EventKind::ReviewRequested {
                task: id.to_string(),
                attempt: 1,
                reviewer: String::from("codex"),
                degraded: false,
                note: None,
                head: None,
            },
        ),
        ev(
            seq + 4,
            EventKind::GatePassed {
                task: id.to_string(),
                attempt: 1,
                gate: String::from("review"),
                findings: Vec::new(),
                source: Some(ReviewSource {
                    reviewer: String::from("codex"),
                    findings_sha256: String::from(
                        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                    ),
                    request_seq: seq + 3,
                }),
            },
        ),
        ev(
            seq + 5,
            EventKind::TaskPrOpened {
                task: id.to_string(),
                number,
                url: format!("https://example.invalid/pull/{number}"),
                head: branch.to_string(),
            },
        ),
    ]
}

/// Task `a` driven from added to ready to land, with one passing check and an
/// independent, engine-recorded review.
fn ready(seq: u64, commit: &str) -> Vec<Event> {
    ready_task(seq, "A", commit, "/wt/A", "shprd/r1/A", 1)
}

/// A real git worktree with one commit: `(guard, path, sha)`. A reviewed task
/// whose tip cannot be read is held from landing, so a test that lands one needs
/// a worktree the pass can read.
fn real_tip() -> (TempDir, String, String) {
    let dir = TempDir::new().expect("temp dir");
    git_in(dir.path(), &["init", "-b", "main"]);
    std::fs::write(dir.path().join("a.txt"), "a\n").expect("write");
    git_in(dir.path(), &["add", "a.txt"]);
    git_in(dir.path(), &["commit", "-m", "work"]);
    let sha = git_in(dir.path(), &["rev-parse", "HEAD"]);
    let path = dir.path().display().to_string();
    (dir, path, sha.trim().to_string())
}

/// [`real_tip`] with the task's branch at its commit: every step reads the
/// branch ref, never the worktree's `HEAD`.
fn real_tip_on_branch() -> (TempDir, String, String) {
    let tip = real_tip();
    git_in(Path::new(&tip.1), &["branch", "shprd/r1/A"]);
    tip
}

/// Like `ready`, with the attempt's worktree and commit read from `tip`.
fn ready_at(seq: u64, tip: &(TempDir, String, String)) -> Vec<Event> {
    ready_task(seq, "A", &tip.2, &tip.1, "shprd/r1/A", 1)
}

/// The config a pass runs under: `merge`, four slots.
fn config(merge: shprd_core::config::MergePolicy) -> Config {
    Config {
        land: Land {
            merge,
            protected: Vec::new(),
        },
        ..Config::default()
    }
}

/// A starter that records the attempt and says so.
fn recording_start(calls: Arc<Mutex<Vec<String>>>) -> shprd_server::Starter {
    Arc::new(move |_repo: &Path, task: &str| {
        calls
            .lock()
            .map_err(|_| String::from("the call log is poisoned"))?
            .push(task.to_string());
        Ok(format!("started {task}"))
    })
}

#[test]
fn a_reviewed_task_whose_worktree_cannot_be_read_is_not_landed_even_with_no_live_pane() {
    // The worker may have committed after the review and exited; with the tip
    // unreadable and no pane, the land must still wait (fail closed).
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    let fixture = Fixture::new(log);
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(SharedFake::new(vec![])),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    let report = worker.tick().expect("the pass ran");
    assert!(
        !report.steps.iter().any(|step| step.action == "land"),
        "{:?}",
        report.steps
    );
    assert_eq!(
        fixture.state().tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Passed)
    );
}

/// A facts source whose host cannot be asked.
struct UnreadableHost;

impl FactsSource for UnreadableHost {
    fn pr(&self, _task: &shprd_core::state::Task, _state: &RunState) -> Option<PrFacts> {
        Some(PrFacts::default())
    }

    fn live(&self, _state: &RunState) -> BTreeSet<String> {
        BTreeSet::new()
    }

    fn live_checked(&self, _state: &RunState) -> Option<BTreeSet<String>> {
        None
    }
}

/// A facts source whose host is the scripted fake multiplexer: the liveness
/// reading is a real `list_agents` call, so a scripted failure of that call is
/// a host that cannot be asked.
struct MuxFacts {
    /// The fake host.
    mux: Arc<shprd_mux::fake::FakeMux>,
    /// What the forge says, by task.
    prs: BTreeMap<String, PrFacts>,
}

impl FactsSource for MuxFacts {
    fn pr(&self, task: &shprd_core::state::Task, _state: &RunState) -> Option<PrFacts> {
        Some(self.prs.get(&task.id).cloned().unwrap_or_default())
    }

    fn live(&self, state: &RunState) -> BTreeSet<String> {
        self.live_checked(state).unwrap_or_default()
    }

    fn live_checked(&self, _state: &RunState) -> Option<BTreeSet<String>> {
        use shprd_mux::Host;
        let agents = self.mux.list_agents().ok()?;
        Some(
            agents
                .into_iter()
                .filter(|agent| agent.live)
                .filter_map(|agent| agent.task)
                .collect(),
        )
    }
}

/// A fake host with a live worker agent on `task`.
fn host_with_worker(task: &str) -> Arc<shprd_mux::fake::FakeMux> {
    use shprd_mux::Host;
    let mux = Arc::new(shprd_mux::fake::FakeMux::default());
    let space = mux.add_space("shprd test", Path::new("/tmp"));
    mux.spawn_agent(&shprd_mux::AgentLaunch {
        space: &space,
        title: "worker",
        argv: &["sh".to_string()],
        env: &[],
        cwd: Path::new("/tmp"),
        role: shprd_mux::AgentRole::Worker,
        task: Some(task),
        program: "sh",
        parent: None,
    })
    .expect("the fake host starts a worker");
    mux
}

#[test]
fn a_host_that_cannot_be_asked_is_unknown_so_the_pass_takes_no_step_on_it() {
    // A queued task is not started on a host nobody could ask; the pass says
    // so rather than going quiet.
    let log = vec![started(), added(2, "C2")];
    let fixture = Fixture::new(log);
    let started_calls = Arc::new(Mutex::new(Vec::new()));
    let worker = fixture.worker(
        Arc::new(UnreadableHost),
        Arc::new(SharedFake::new(vec![])),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::clone(&started_calls)),
    );
    let report = worker.tick().expect("the pass ran");
    assert!(
        report.steps.iter().all(|step| step.action == "host"),
        "{:?}",
        report.steps
    );
    assert!(started_calls.lock().expect("lock").is_empty());
}

#[test]
fn a_host_that_cannot_be_asked_skips_only_the_steps_that_need_it() {
    // MS7 / MA4: one unanswerable host call used to skip the whole pass. A
    // reviewer's finished verdict is still collected, a timed-out ask is still
    // swept, and the pass is recorded naming the host. No start is planned.
    let mut log = vec![started(), added(2, "A")];
    log.extend(handed_in(3));
    log.push(ev(
        5,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 1,
            reviewer: String::from("codex"),
            degraded: false,
            note: None,
            head: None,
        },
    ));
    log.push(added(6, "B"));
    let fixture = Fixture::new(log);
    write_findings(&fixture, "A", "[]");
    let started_calls = Arc::new(Mutex::new(Vec::new()));
    let swept = Arc::new(Mutex::new(0_u32));
    let counter = Arc::clone(&swept);
    let mut worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );
    let mux = host_with_worker("B");
    mux.failing_call("list_agents", None, "the host does not answer");
    worker.facts = Arc::new(MuxFacts {
        mux: Arc::clone(&mux),
        prs: BTreeMap::new(),
    });
    worker.start = recording_start(Arc::clone(&started_calls));
    worker.sweep_asks = Some(Arc::new(move |_repo: &Path| {
        *counter.lock().expect("lock") += 1;
        Vec::new()
    }));

    let report = worker.tick().expect("the pass ran");
    assert!(
        report
            .steps
            .iter()
            .any(|step| step.action == "verdict" && step.ok),
        "the verdict is collected: {:?}",
        report.steps
    );
    assert!(
        report
            .steps
            .iter()
            .all(|step| !matches!(step.action.as_str(), "start" | "send_back" | "clean")),
        "{:?}",
        report.steps
    );
    assert!(started_calls.lock().expect("lock").is_empty());
    assert_eq!(*swept.lock().expect("lock"), 1, "the ask sweep still runs");
    let state = fixture.state();
    assert_eq!(
        state.tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Passed)
    );

    let dir = shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None));
    let last = shprd_server::LastPass::read(&dir, &fixture.repo).expect("the pass is recorded");
    let host = last
        .failed
        .iter()
        .find(|step| step.step == "host")
        .expect("the host is named");
    assert!(host.error.contains("host"), "{}", host.error);
}

#[test]
fn a_host_that_stays_unreadable_three_passes_raises_one_card_and_closes_it_when_it_answers() {
    let fixture = Fixture::new(vec![started()]);
    let mux = host_with_worker("B");
    mux.failing_call("list_agents", None, "the host does not answer");
    let worker = fixture.worker(
        Arc::new(MuxFacts {
            mux: Arc::clone(&mux),
            prs: BTreeMap::new(),
        }),
        Arc::new(SharedFake::new(vec![])),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    let open_cards = |fixture: &Fixture| {
        let board = shprd_server::snapshot::snapshot(&fixture.state(), SystemClock.now_ms());
        board.needs.len()
    };
    for pass in 1..=2 {
        worker.tick().expect("the pass ran");
        assert_eq!(open_cards(&fixture), 0, "pass {pass} is not yet a card");
    }
    worker.tick().expect("the third pass");
    assert_eq!(open_cards(&fixture), 1, "{:?}", fixture.state().escalations);
    let card = &fixture.state().escalations[0];
    assert_eq!(card.task, None);
    assert!(card.body.contains("host"), "{}", card.body);

    worker.tick().expect("the fourth pass");
    assert_eq!(
        fixture.state().escalations.len(),
        1,
        "one card, not one per pass"
    );

    mux.failing_call("list_agents", Some(0), "answers again");
    worker.tick().expect("the pass after the host answers");
    assert_eq!(open_cards(&fixture), 0, "the card closes");
}

#[test]
fn a_forge_that_cannot_be_asked_yields_no_action_that_depends_on_it() {
    // The forge fails every call, as one that is down would. A readiness
    // decision that needs its word must not be made.
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    let fixture = Fixture::new(log);
    let forge: SharedForge = Arc::new(NoForge);
    let facts: Arc<dyn FactsSource> = Arc::new(shprd_server::LiveFacts::new(
        Arc::clone(&forge),
        Arc::new(|_state| BTreeSet::new()),
    ));
    let worker = fixture.worker(
        facts,
        forge,
        config(shprd_core::config::MergePolicy::Checks),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    let report = worker.tick().expect("the pass ran");
    // The only step allowed is the card for a branch that has moved: it needs
    // the worktree, not the forge.
    assert!(
        report.steps.iter().all(|step| step.action == "needs_you"),
        "nothing may depend on a forge that said nothing: {:?}",
        report.steps
    );
    assert_eq!(
        fixture.state().tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Passed),
        "the task was left exactly as it was"
    );
}

#[test]
fn a_pass_publishes_its_writes_on_the_service_hub() {
    // The service's tick and its API share one change counter, so a task the
    // tick started wakes a long poll exactly as one added through the API does.
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    let fixture = Fixture::new(log);
    let forge: SharedForge = Arc::new(SharedFake::new(Vec::new()));
    let mut facts = Scripted::default();
    facts.prs.insert(
        String::from("A"),
        PrFacts {
            open: false,
            merged: true,
            checks: Some(true),
            head: Some(String::from("abc123")),
            number: Some(1),
            ..Default::default()
        },
    );
    let hub = Hub::new();
    let worker = Worker {
        repo: fixture.repo.clone(),
        home: fixture.home.clone(),
        state_dir: shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None)),
        config: config(shprd_core::config::MergePolicy::Ask),
        facts: Arc::new(facts),
        fallback: None,
        forge,
        local: false,
        start: recording_start(Arc::new(Mutex::new(Vec::new()))),
        fix_clash: None,
        review: None,
        close_reviewer: None,
        switch_reviewers: None,
        probe_stuck: None,
        close_worker: None,
        sweep_asks: None,
        actor: Actor::Engine,
        after_write: None,
        hub: hub.clone(),
        news: None,
        free_space: None,
        history: None,
    };
    let report = worker.tick().expect("the pass ran");
    let seq = report.last_seq().expect("the pass wrote something");
    assert_eq!(hub.last(), seq, "the write was published");
}

#[test]
fn a_failing_step_is_recorded_and_the_others_still_run() {
    let fixture = Fixture::new(vec![started(), added(2, "A"), added(3, "B")]);
    let forge: SharedForge = Arc::new(NoForge);
    let facts = Arc::new(Scripted::default());
    let start: shprd_server::Starter = Arc::new(|_repo: &Path, task: &str| {
        if task == "A" {
            return Err(String::from("no agent CLI is installed"));
        }
        Ok(format!("started {task}"))
    });
    let worker = fixture.worker(
        facts,
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        start,
    );
    let report = worker.tick().expect("the pass ran");

    assert_eq!(report.steps.len(), 2, "both tasks were attempted");
    let first = report.steps.first().expect("A's step");
    assert_eq!(first.task, "A");
    assert!(!first.ok, "the failure is recorded: {first:?}");
    assert!(first.detail.contains("no agent CLI"), "{first:?}");
    let second = report.steps.get(1).expect("B's step");
    assert_eq!(second.task, "B");
    assert!(second.ok, "B was not held up by A: {second:?}");
    assert!(!report.ok(), "the pass reports the failure it saw");
}

#[test]
fn a_failed_step_is_readable_after_the_pass() {
    // Bug 1 of the M9 gate: a failing step said so only through a
    // `tracing::warn!` that nothing printed, so the person saw a board that did
    // not move and nothing more. The pass now leaves its outcome where
    // `shprd status` and `GET /api/state` read it.
    let fixture = Fixture::new(vec![started(), added(2, "A")]);
    let forge: SharedForge = Arc::new(NoForge);
    let facts = Arc::new(Scripted::default());
    let start: shprd_server::Starter =
        Arc::new(|_repo: &Path, _task: &str| Err(String::from("no agent CLI is installed")));
    let worker = fixture.worker(
        facts,
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        start,
    );
    let report = worker.tick().expect("the pass ran");
    assert!(!report.ok(), "the pass failed a step");

    let dir = shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None));
    let last = shprd_server::LastPass::read(&dir, &fixture.repo).expect("the pass is recorded");
    assert_eq!(last.run.as_deref(), Some("r1"));
    assert_eq!(last.steps, report.steps.len());
    assert_eq!(
        last.failed,
        vec![shprd_server::FailedStep {
            task: String::from("A"),
            step: String::from("start"),
            error: String::from("no agent CLI is installed"),
        }],
        "the step's own error is what the person reads"
    );

    // The next pass that works replaces it: the file is about the last pass,
    // never about the worst one.
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.tick().expect("the second pass ran");
    let last = shprd_server::LastPass::read(&dir, &fixture.repo).expect("the pass is recorded");
    assert!(last.failed.is_empty(), "{:?}", last.failed);
}

#[test]
fn a_step_that_fails_the_same_way_three_passes_asks_a_person_once() {
    // Bug 3 of gate run #4: a `start` that failed every pass warned every pass
    // and never reached a person, so the board showed an unchanged row while
    // 99 identical lines went to a terminal nobody read. The third identical
    // failure is a card, recorded once, naming the step and its error.
    let fixture = Fixture::new(vec![started(), added(2, "C2")]);
    let start: shprd_server::Starter =
        Arc::new(|_repo: &Path, _task: &str| Err(String::from("no agent CLI is installed for C2")));
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Auto),
        start,
    );

    for pass in 1..=2 {
        let report = worker.tick().expect("the pass ran");
        assert!(!report.ok(), "pass {pass} failed as scripted");
        let state = fixture.state();
        assert!(
            state.escalations.is_empty(),
            "pass {pass} is a warning, not yet a card: {:?}",
            state.escalations
        );
    }

    worker.tick().expect("the third pass ran");
    let state = fixture.state();
    assert_eq!(state.escalations.len(), 1, "{:?}", state.escalations);
    let card = &state.escalations[0];
    assert_eq!(card.task.as_deref(), Some("C2"));
    assert!(
        card.body
            .contains("its `start` step has failed the same way 3 passes in a row"),
        "{}",
        card.body
    );
    assert!(
        card.body.contains("(C2·a0)"),
        "the card is about the attempt the failure happened in, so a fix or a \
         new attempt retires it: {}",
        card.body
    );
    assert!(
        card.body.contains("no agent CLI is installed"),
        "the card names the error: {}",
        card.body
    );
    assert!(
        card.default_action.contains("retries `start`"),
        "the card says what happens once it is fixed: {}",
        card.default_action
    );

    // A fourth pass writes no second card for the same run of failures.
    worker.tick().expect("the fourth pass ran");
    assert_eq!(
        fixture.state().escalations.len(),
        1,
        "one run of failures is one card"
    );

    // And the board reads the card as the person's: the row says Needs you,
    // exactly as `needs` does.
    let now = SystemClock.now_ms();
    let board = shprd_server::snapshot::snapshot(&fixture.state(), now);
    assert_eq!(board.needs.len(), 1, "{:?}", board.needs);
    let row = board
        .tasks
        .iter()
        .find(|task| task.id == "C2")
        .expect("C2's row");
    assert_eq!(
        row.derived.status,
        shprd_server::dto::DerivedStatusDto::NeedsYou,
        "{:?}",
        row.derived
    );
}

#[test]
fn a_pass_that_cannot_read_the_run_is_recorded_too() {
    // The one failure that ends a pass before any step runs is the one a
    // person must hear about, because nothing else will move.
    let fixture = Fixture::new(vec![started()]);
    std::fs::write(
        fixture.repo.join(".shprd").join("events.jsonl"),
        "not an event\n",
    )
    .expect("a broken log");

    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    assert!(worker.tick().is_err(), "a broken log ends the pass");

    let dir = shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None));
    let last = shprd_server::LastPass::read(&dir, &fixture.repo).expect("the failure is recorded");
    let failed = last.failed.first().expect("one failed step");
    assert_eq!(failed.step, "pass");
    assert!(
        !failed.error.is_empty(),
        "the reason the pass could not run is carried"
    );
}

#[test]
fn a_pass_that_starts_a_task_records_it_once() {
    let fixture = Fixture::new(vec![started(), added(2, "A")]);
    let forge: SharedForge = Arc::new(NoForge);
    let facts = Arc::new(Scripted::default());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let worker = fixture.worker(
        facts,
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::clone(&calls)),
    );
    let report = worker.tick().expect("the pass ran");
    assert_eq!(report.steps.len(), 1);
    assert!(report.steps[0].ok);
    assert_eq!(*calls.lock().expect("the call log"), vec!["A".to_string()]);
}

#[test]
fn a_paused_pass_starts_nothing_and_the_pass_after_the_resume_does() {
    let fixture = Fixture::new(vec![started(), added(2, "A")]);
    // The person's pause is in the log, so it holds across a restart.
    append(&fixture, Actor::Human, EventKind::RunPaused);
    let forge: SharedForge = Arc::new(NoForge);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::clone(&calls)),
    );
    for _ in 0..2 {
        let report = worker.tick().expect("the pass ran");
        assert!(report.steps.is_empty(), "{:?}", report.steps);
    }
    assert!(calls.lock().expect("the call log").is_empty());

    append(&fixture, Actor::Human, EventKind::RunResumed);
    let report = worker.tick().expect("the pass ran");
    assert_eq!(report.steps.len(), 1, "{:?}", report.steps);
    assert!(report.steps[0].ok);
    assert_eq!(*calls.lock().expect("the call log"), vec!["A".to_string()]);
}

#[test]
fn a_paused_pass_lands_nothing_and_the_pass_after_the_resume_lands() {
    let tip = real_tip_on_branch();
    let mut log = vec![started()];
    log.extend(ready_at(2, &tip));
    let fixture = Fixture::new(log);
    append(&fixture, Actor::Human, EventKind::RunPaused);
    let forge = Arc::new(SharedFake::new(vec![]));
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    let report = worker.tick().expect("the pass ran");
    assert!(
        report.steps.iter().all(|step| step.action != "land"),
        "{:?}",
        report.steps
    );
    let landed = |fixture: &Fixture| {
        fixture
            .events()
            .iter()
            .any(|e| matches!(e.kind, EventKind::TaskLanded { .. }))
    };
    assert!(!landed(&fixture));

    append(&fixture, Actor::Human, EventKind::RunResumed);
    let report = worker.tick().expect("the pass ran");
    assert!(
        report.steps.iter().any(|step| step.action == "land"),
        "{:?}",
        report.steps
    );
}

/// A task that spawned and handed in, with one passing check and no review yet.
fn handed_in(seq: u64) -> Vec<Event> {
    handed_in_attempt(seq, 1)
}

/// [`handed_in`] for attempt `attempt`.
fn handed_in_attempt(seq: u64, attempt: u32) -> Vec<Event> {
    vec![
        ev(
            seq,
            EventKind::Spawned {
                task: String::from("A"),
                attempt,
                agent: String::from("claude"),
                model: None,
                worktree: String::from("/wt/A"),
                branch: String::from("shprd/r1/A"),
            },
        ),
        ev(
            seq + 1,
            EventKind::Reported {
                task: String::from("A"),
                attempt,
                status: ReportStatus::Completed,
                summary: String::from("done"),
                tests: Vec::new(),
                checks: vec![CheckReport {
                    gate: String::from("tests"),
                    command: String::from("cargo test"),
                    exit_code: Some(0),
                    output_tail: String::new(),
                    pre_existing: None,
                }],
                changed_paths: Vec::new(),
                commit: Some(String::from("abc123")),
                skills_used: Vec::new(),
                proofs: Vec::new(),
            },
        ),
    ]
}

#[test]
fn a_hand_in_starts_the_engine_reviewer() {
    // The worker hands in and the pass starts the reviewer, through the same
    // review path the verb uses.
    let mut log = vec![started(), added(2, "A")];
    log.extend(handed_in(3));
    let fixture = Fixture::new(log);
    // A reviewer is configured the M9.3 way: a role that names a program.
    fixture
        .settings("version = 1\n\n[roles.reviewer]\nagent = \"codex\"\nmodel = \"gpt-5-codex\"\n");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&calls);
    let review: shprd_server::Reviewer = Arc::new(move |_repo: &Path, task: &str| {
        recorded
            .lock()
            .map_err(|_| String::from("the call log is poisoned"))?
            .push(task.to_string());
        Ok(format!("started a reviewer on {task}"))
    });
    let worker = Worker {
        repo: fixture.repo.clone(),
        home: fixture.home.clone(),
        state_dir: shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None)),
        config: config(shprd_core::config::MergePolicy::Auto),
        facts: Arc::new(Scripted::default()),
        fallback: None,
        forge: Arc::new(NoForge),
        local: false,
        start: recording_start(Arc::new(Mutex::new(Vec::new()))),
        fix_clash: None,
        review: Some(review),
        close_reviewer: None,
        switch_reviewers: None,
        probe_stuck: None,
        close_worker: None,
        sweep_asks: None,
        actor: Actor::Engine,
        after_write: None,
        hub: Hub::new(),
        news: None,
        free_space: None,
        history: None,
    };

    let report = worker.tick().expect("the pass ran");

    assert_eq!(report.steps.len(), 1, "{:?}", report.steps);
    assert!(report.steps[0].ok, "{:?}", report.steps);
    assert_eq!(report.steps[0].action, "review");
    assert_eq!(report.steps[0].task, "A");
    assert_eq!(*calls.lock().expect("the call log"), vec!["A".to_string()]);
}

#[test]
fn a_pass_without_a_reviewer_passes_the_hand_in_on_its_checks() {
    // The review path is wired, but the settings name no reviewer: review is
    // off, so there is nothing to start and the clean hand-in passes on its
    // checks, recorded as a skipped review (never as a review verdict).
    let mut log = vec![started(), added(2, "A")];
    log.extend(handed_in(3));
    let fixture = Fixture::new(log);
    let review: shprd_server::Reviewer =
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}")));
    let worker = Worker {
        repo: fixture.repo.clone(),
        home: fixture.home.clone(),
        state_dir: shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None)),
        config: config(shprd_core::config::MergePolicy::Auto),
        facts: Arc::new(Scripted::default()),
        fallback: None,
        forge: Arc::new(NoForge),
        local: false,
        start: recording_start(Arc::new(Mutex::new(Vec::new()))),
        fix_clash: None,
        review: Some(review),
        close_reviewer: None,
        switch_reviewers: None,
        probe_stuck: None,
        close_worker: None,
        sweep_asks: None,
        actor: Actor::Engine,
        after_write: None,
        hub: Hub::new(),
        news: None,
        free_space: None,
        history: None,
    };

    let report = worker.tick().expect("the pass ran");

    let actions: Vec<&str> = report.steps.iter().map(|s| s.action.as_str()).collect();
    assert_eq!(actions, ["skip_review"], "{:?}", report.steps);
    // A second pass has nothing left to do: the skip is recorded once.
    let again = worker.tick().expect("the pass ran");
    assert!(again.steps.is_empty(), "{:?}", again.steps);
}

/// A worker over `fixture` whose review path is `review`.
fn reviewing(fixture: &Fixture, review: shprd_server::Reviewer) -> Worker {
    Worker {
        repo: fixture.repo.clone(),
        home: fixture.home.clone(),
        state_dir: shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None)),
        config: config(shprd_core::config::MergePolicy::Auto),
        facts: Arc::new(Scripted::default()),
        fallback: None,
        forge: Arc::new(NoForge),
        local: false,
        start: recording_start(Arc::new(Mutex::new(Vec::new()))),
        fix_clash: None,
        review: Some(review),
        close_reviewer: None,
        switch_reviewers: None,
        probe_stuck: None,
        close_worker: None,
        sweep_asks: None,
        actor: Actor::Engine,
        after_write: None,
        hub: Hub::new(),
        news: None,
        free_space: None,
        history: None,
    }
}

/// Every escalation the fixture's log holds, as (task, body, default action).
fn escalations(fixture: &Fixture) -> Vec<(Option<String>, String, String)> {
    fixture
        .events()
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::Escalated {
                task,
                body,
                default_action,
            } => Some((task, body, default_action)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_review_that_fails_after_its_request_is_escalated_once() {
    // The real review records its request before it opens the tab (so `land`
    // can trust it), so a multiplexer that is down leaves a request with no
    // reviewer and no request-less retry. The pass must tell the person.
    let mut log = vec![started(), added(2, "A")];
    log.extend(handed_in(3));
    let fixture = Fixture::new(log);
    fixture
        .settings("version = 1\n\n[roles.reviewer]\nagent = \"codex\"\nmodel = \"gpt-5-codex\"\n");
    let review: shprd_server::Reviewer = Arc::new(move |repo: &Path, task: &str| {
        // What `review()` does before the tab: record who reviews this attempt.
        let path = repo.join(".shprd").join("events.jsonl");
        let mut log = EventLog::open(&path).map_err(|err| err.to_string())?;
        log.append(
            Actor::Engine,
            EventKind::ReviewRequested {
                task: task.to_string(),
                attempt: 1,
                reviewer: String::from("codex"),
                degraded: false,
                note: None,
                head: None,
            },
            &SystemClock,
        )
        .map_err(|err| err.to_string())?;
        Err(String::from("the multiplexer is not running"))
    });
    let worker = reviewing(&fixture, review);

    let first = worker.tick().expect("the pass ran");
    assert_eq!(first.steps.len(), 1, "{:?}", first.steps);
    assert_eq!(first.steps[0].action, "review");
    assert!(!first.steps[0].ok, "{:?}", first.steps);

    let recorded = escalations(&fixture);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    let (task, body, action) = &recorded[0];
    assert_eq!(task.as_deref(), Some("A"));
    assert!(
        body.starts_with("A: the engine's review did not start: "),
        "{body}"
    );
    assert!(body.contains("the multiplexer is not running"), "{body}");
    assert!(action.contains("--again"), "{action}");

    // The recorded request is what stops the next pass planning it again.
    let second = worker.tick().expect("the second pass ran");
    assert!(second.steps.is_empty(), "{:?}", second.steps);
    assert_eq!(
        escalations(&fixture).len(),
        1,
        "the escalation is said once"
    );
}

#[test]
fn a_review_the_cross_vendor_rule_refuses_is_escalated_once() {
    // A refusal records no request, so every pass plans the step again; the
    // person hears once, not once per pass.
    let mut log = vec![started(), added(2, "A")];
    log.extend(handed_in(3));
    let fixture = Fixture::new(log);
    fixture.settings("version = 1\n\n[roles.reviewer]\nagent = \"pi\"\nmodel = \"deepseek/deepseek-v4.1-flash\"\n");
    let review: shprd_server::Reviewer = Arc::new(move |_repo: &Path, _task: &str| {
        Err(String::from(
            "the reviewer and the worker both run models from the deepseek family",
        ))
    });
    let worker = reviewing(&fixture, review);

    for _ in 0..2 {
        let report = worker.tick().expect("the pass ran");
        assert_eq!(report.steps.len(), 1, "{:?}", report.steps);
        assert!(!report.steps[0].ok, "{:?}", report.steps);
    }

    let escalations = escalations(&fixture);
    assert_eq!(escalations.len(), 1, "{escalations:?}");
    assert!(
        escalations[0]
            .1
            .contains("both run models from the deepseek family"),
        "{escalations:?}"
    );
}

/// Runs git in `dir` and returns its trimmed stdout, asserting success.
fn git_in(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "shprd tests")
        .env("GIT_AUTHOR_EMAIL", "tests@example.invalid")
        .env("GIT_COMMITTER_NAME", "shprd tests")
        .env("GIT_COMMITTER_EMAIL", "tests@example.invalid")
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    // The engine's own merges (an update, a landing) run in these repositories
    // with no identity of ours: a CI runner has none, so give the repo one.
    if args.first() == Some(&"init") {
        for (key, value) in [
            ("user.name", "shprd tests"),
            ("user.email", "tests@example.invalid"),
        ] {
            git_in(dir, &["config", key, value]);
        }
    }
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Gives `repo` a bare remote named `origin`, so a landing goes to the run's
/// integration branch rather than the person's own checkout.
fn add_remote(repo: &Path) -> TempDir {
    let remote = TempDir::new().expect("remote dir");
    git_in(remote.path(), &["init", "--bare", "-b", "main"]);
    git_in(
        repo,
        &[
            "remote",
            "add",
            "origin",
            &remote.path().display().to_string(),
        ],
    );
    remote
}

/// Appends one event to `fixture`'s log as `actor`, the way a verb would.
fn append(fixture: &Fixture, actor: Actor, kind: EventKind) {
    let path = fixture.repo.join(".shprd").join("events.jsonl");
    let mut log = EventLog::open(&path).expect("open the log");
    log.append(actor, kind, &SystemClock)
        .expect("the event is legal");
}

/// A starter that records an attempt the way `shprd agent spawn --task` does:
/// a real worktree on the task's branch, and the `Spawned` event.
///
/// The worktree is created once and reused by the attempt after it, because a
/// retry replaces the attempt on the same path and branch and the real spawn's
/// archiving is tested where it lives.
fn real_start(
    repo: PathBuf,
    home: PathBuf,
    worktree: PathBuf,
    branch: String,
) -> shprd_server::Starter {
    Arc::new(move |_repo: &Path, task: &str| {
        if !worktree.is_dir() {
            shprd_git::worktree::create(
                &repo,
                &shprd_git::worktree::Layout::default_for_home(&home),
                "r1",
                task,
                "integration/m8",
            )
            .map_err(|err| err.to_string())?;
        }
        let path = repo.join(".shprd").join("events.jsonl");
        let mut log = EventLog::open(&path).map_err(|err| err.to_string())?;
        let events = EventLog::read_all(&path)
            .map_err(|err| err.to_string())?
            .events;
        let attempt = RunState::fold(&events)
            .map_err(|err| err.to_string())?
            .tasks
            .get(task)
            .map(|found| found.attempts.len() as u32 + 1)
            .unwrap_or(1);
        log.append(
            Actor::Engine,
            EventKind::Spawned {
                task: task.to_string(),
                attempt,
                agent: String::from("claude"),
                model: None,
                worktree: worktree.display().to_string(),
                branch: branch.clone(),
            },
            &SystemClock,
        )
        .map_err(|err| err.to_string())?;
        Ok(format!("started {task} attempt {attempt}"))
    })
}

#[test]
fn a_failed_review_is_sent_back_and_the_second_round_lands() {
    // Bug 2 of the M9 gate: a review that failed with a round left must send the
    // task back by itself, with the reviewer's findings in the new brief, and
    // the attempt after it lands under `auto` with no hand work at all.
    let fixture = Fixture::plain(vec![started(), added(2, "A")]);
    // A repository a landing can merge into. It has a remote, so the run's own
    // integration worktree is where `auto` lands (a repository with none lands
    // on the person's own branch instead).
    git_in(&fixture.repo, &["init", "-b", "main"]);
    let _remote = add_remote(&fixture.repo);
    std::fs::write(fixture.repo.join("seed.txt"), "the seed\n").expect("write the seed");
    git_in(&fixture.repo, &["add", "seed.txt"]);
    git_in(&fixture.repo, &["commit", "-m", "seed"]);
    git_in(&fixture.repo, &["branch", "integration/m8"]);

    let home = fixture.home.clone();
    let layout = shprd_git::worktree::Layout::default_for_home(&home);
    let repo_name = fixture
        .repo
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .expect("the repo has a name");
    let worktree = layout.path(&repo_name, "r1", "A");
    let branch = layout.branch_name("r1", "A");
    let start = real_start(
        fixture.repo.clone(),
        home.clone(),
        worktree.clone(),
        branch.clone(),
    );
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Auto),
        start,
    );
    worker.local = true;

    // Pass 1: the queued task starts, and the worktree is real.
    let first = worker.tick().expect("the first pass ran");
    assert_eq!(first.steps.len(), 1, "{first:?}");
    assert_eq!(first.steps[0].action, "start", "{first:?}");
    assert_eq!(first.steps[0].task, "A");
    assert!(worktree.is_dir(), "{}", worktree.display());

    // The worker commits and hands in; the engine asks for its review, and the
    // reviewer finds something that blocks.
    std::fs::write(worktree.join("task-A.txt"), "one\n").expect("write the work");
    git_in(&worktree, &["add", "task-A.txt"]);
    git_in(&worktree, &["commit", "-m", "the work"]);
    let head = git_in(&worktree, &["rev-parse", "HEAD"]);
    append(
        &fixture,
        Actor::Agent {
            id: String::from("claude"),
        },
        EventKind::Reported {
            task: String::from("A"),
            attempt: 1,
            status: ReportStatus::Completed,
            summary: String::from("done"),
            tests: Vec::new(),
            checks: vec![CheckReport {
                gate: String::from("tests"),
                command: String::from("true"),
                exit_code: Some(0),
                output_tail: String::new(),
                pre_existing: None,
            }],
            changed_paths: vec![String::from("task-A.txt")],
            commit: Some(head),
            skills_used: Vec::new(),
            proofs: Vec::new(),
        },
    );
    append(
        &fixture,
        Actor::Engine,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 1,
            reviewer: String::from("codex"),
            degraded: false,
            note: None,
            head: None,
        },
    );
    write_findings_for_attempt(
        &fixture,
        "A",
        1,
        r#"[{"severity":"critical","title":"the retry loses the batch","detail":"do not drop it"}]"#,
    );

    // Pass 2: the pass decides the review, and one of two rounds is spent.
    let second = worker.tick().expect("the second pass ran");
    assert_eq!(second.steps.len(), 1, "{second:?}");
    assert_eq!(second.steps[0].action, "verdict", "{second:?}");
    assert_eq!(
        fixture.state().tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Failed),
        "a blocking finding fails the attempt"
    );

    // Pass 3: the failed review sends the task back by itself.
    let third = worker.tick().expect("the third pass ran");
    assert_eq!(third.steps.len(), 1, "{third:?}");
    assert_eq!(third.steps[0].action, "send_back", "{third:?}");
    assert!(third.steps[0].ok, "{third:?}");
    let state = fixture.state();
    let task = state.tasks.get("A").expect("the task");
    assert_eq!(
        task.attempts.last().map(|attempt| attempt.n),
        Some(2),
        "the send-back started a second attempt"
    );
    let spawned = fixture
        .events()
        .into_iter()
        .rev()
        .find(|event| matches!(event.kind, EventKind::Spawned { .. }))
        .expect("the new attempt is in the log");
    assert_eq!(spawned.actor, Actor::Engine, "the engine records it");

    // The brief the second attempt gets carries the reviewer's findings, because
    // the spawn path renders it from the gate the log holds.
    let brief = shprd_views::brief::task_brief(&shprd_views::brief::BriefInput {
        task,
        run: "r1",
        attempt: 2,
        agent: "claude",
        model: None,
        branch: &branch,
        worktree: &worktree.display().to_string(),
        skills: &[],
        gates: &[],
        archive: None,
        prompt: None,
        ask: shprd_views::brief::AskRoute::Hook,
        proof: true,
        settings: None,
        role: None,
        warnings: &[],
        program_line: None,
        reviewer_prompt: None,
    });
    assert!(
        brief.contains("## Why the previous attempt was sent back"),
        "{brief}"
    );
    assert!(
        brief.contains("the retry loses the batch"),
        "the findings reach the new brief: {brief}"
    );

    // The second attempt fixes it and hands in; its review passes.
    std::fs::write(worktree.join("task-A.txt"), "one\ntwo\n").expect("write the fix");
    git_in(&worktree, &["add", "task-A.txt"]);
    git_in(&worktree, &["commit", "-m", "the fix"]);
    let fixed = git_in(&worktree, &["rev-parse", "HEAD"]);
    append(
        &fixture,
        Actor::Agent {
            id: String::from("claude"),
        },
        EventKind::Reported {
            task: String::from("A"),
            attempt: 2,
            status: ReportStatus::Completed,
            summary: String::from("fixed"),
            tests: Vec::new(),
            checks: vec![CheckReport {
                gate: String::from("tests"),
                command: String::from("true"),
                exit_code: Some(0),
                output_tail: String::new(),
                pre_existing: None,
            }],
            changed_paths: vec![String::from("task-A.txt")],
            commit: Some(fixed),
            skills_used: Vec::new(),
            proofs: Vec::new(),
        },
    );
    append(
        &fixture,
        Actor::Engine,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 2,
            reviewer: String::from("codex"),
            degraded: false,
            note: None,
            head: None,
        },
    );
    write_findings_for_attempt(&fixture, "A", 2, "[]");

    let fourth = worker.tick().expect("the fourth pass ran");
    assert_eq!(fourth.steps.len(), 1, "{fourth:?}");
    assert_eq!(fourth.steps[0].action, "verdict", "{fourth:?}");
    assert_eq!(
        fixture.state().tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Passed),
        "a clean review passes"
    );

    // The next pass lands it under `auto`, into the run's integration branch.
    let fifth = worker.tick().expect("the fifth pass ran");
    assert_eq!(fifth.steps.len(), 1, "{fifth:?}");
    assert_eq!(fifth.steps[0].action, "land", "{fifth:?}");
    assert!(fifth.steps[0].ok, "{fifth:?}");
    assert_eq!(
        fixture.state().tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Integrated),
        "the loop closed"
    );
    let integration = layout.path(&repo_name, "r1", "_int");
    assert_eq!(
        git_in(&integration, &["show", "integration/m8:task-A.txt"]),
        "one\ntwo",
        "the task's work is on the integration branch"
    );
    // The worktree let go of the branch once the land was done, so the person's
    // checkout can `git switch` to it; and it is in the resource ledger, so the
    // janitor can list and remove it.
    let head_ref = std::process::Command::new("git")
        .args(["symbolic-ref", "-q", "HEAD"])
        .current_dir(&integration)
        .output()
        .expect("git runs");
    assert!(
        !head_ref.status.success(),
        "the integration worktree is detached between lands"
    );
    git_in(&fixture.repo, &["switch", "integration/m8"]);
    git_in(&fixture.repo, &["switch", "-"]);
    assert!(
        fixture
            .state()
            .resources
            .iter()
            .any(|((kind, name), record)| {
                *kind == shprd_core::event::ResourceKind::Worktree
                    && name == &integration.display().to_string()
                    && record.task.is_none()
            }),
        "the integration worktree is a recorded resource"
    );

    // Nothing is left to do, and the run is quiet as it should be.
    let sixth = worker.tick().expect("the sixth pass ran");
    assert!(sixth.steps.is_empty(), "{sixth:?}");
}

/// The idle sweep is a verb like any other over the integration worktree, so it
/// must not detach the branch while one of them is landing.
///
/// A landing holds the run's integration lock from the moment it opens the
/// worktree to the moment it merges: gate checks, a human's approval and a slow
/// merge all sit inside that window, and the worktree is clean and on the branch
/// the whole time. A sweep that did not take the lock would read that as "idle",
/// detach `HEAD`, and the landing's merge would then land on a detached head
/// while the branch never moved — a task recorded as landed with its work
/// missing from the integration branch.
#[test]
fn a_land_another_process_holds_is_not_waited_for_and_records_no_failure() {
    // Another process (a hand-run `shprd tick`) holds the task's land lock. The
    // pass thread must not wait for it: the step reports "retry next pass".
    let mut log = vec![started()];
    let tip = real_tip_on_branch();
    log.extend(ready_at(2, &tip));
    let fixture = Fixture::new(log);
    let forge = Arc::new(SharedFake::new(vec![]));
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        forge.clone(),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    let repo_name = fixture
        .repo
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .expect("the repo has a name");
    let layout = shprd_git::worktree::Layout::from_settings(&fixture.home, &fixture.repo);
    let held = shprd_git::integrate::lock_land_in(&layout, &repo_name, "A").expect("lock");
    let started_at = std::time::Instant::now();
    let report = worker.tick().expect("the pass ran");
    assert!(
        started_at.elapsed() < std::time::Duration::from_secs(30),
        "the pass must not wait for the land lock"
    );
    drop(held);
    let lands: Vec<_> = report.steps.iter().filter(|s| s.action == "land").collect();
    assert_eq!(lands.len(), 1, "{:?}", report.steps);
    assert!(!lands[0].ok, "{:?}", lands[0]);
    assert!(forge.calls().is_empty(), "{:?}", forge.calls());
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|e| matches!(e.kind, EventKind::TaskLanded { .. }))
            .count(),
        0
    );
}

#[test]
fn the_idle_sweep_leaves_the_integration_branch_alone_while_a_landing_holds_the_lock() {
    let fixture = Fixture::plain(vec![started(), added(2, "A")]);
    git_in(&fixture.repo, &["init", "-b", "main"]);
    std::fs::write(fixture.repo.join("seed.txt"), "the seed\n").expect("write the seed");
    git_in(&fixture.repo, &["add", "seed.txt"]);
    git_in(&fixture.repo, &["commit", "-m", "seed"]);
    git_in(&fixture.repo, &["branch", "integration/m8"]);

    let layout = shprd_git::worktree::Layout::default_for_home(&fixture.home);
    let repo_name = fixture
        .repo
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .expect("the repo has a name");
    let integration = layout.path(&repo_name, "r1", "_int");

    // The worktree a landing leaves behind: on the run's integration branch,
    // clean, and not detached — exactly what the sweep is for.
    std::fs::create_dir_all(integration.parent().expect("a parent")).expect("mkdir");
    git_in(
        &fixture.repo,
        &[
            "worktree",
            "add",
            &integration.display().to_string(),
            "integration/m8",
        ],
    );

    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );

    // A landing (or a sync, a gate, an approval) is in flight: it holds the
    // run's integration lock while it works.
    let held = shprd_git::integrate::lock_run_in(
        &shprd_git::worktree::Layout::from_settings(&fixture.home, &fixture.repo),
        &repo_name,
        "r1",
    )
    .expect("take the run's integration lock");
    let _ = worker
        .tick()
        .expect("the pass ran with a verb holding the lock");
    assert_eq!(
        git_in(&integration, &["symbolic-ref", "--short", "HEAD"]),
        "integration/m8",
        "the sweep must not detach the branch under a landing"
    );

    // The same fixture with the lock free: the sweep does its job.
    drop(held);
    let _ = worker.tick().expect("the idle pass ran");
    let head = std::process::Command::new("git")
        .args(["symbolic-ref", "-q", "HEAD"])
        .current_dir(&integration)
        .output()
        .expect("git runs");
    assert!(
        !head.status.success(),
        "an idle pass releases the branch: {}",
        String::from_utf8_lossy(&head.stdout)
    );
}

#[test]
fn a_merge_the_forge_made_is_recorded_and_never_repeated() {
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    let fixture = Fixture::new(log);
    let forge: SharedForge = Arc::new(SharedFake::new(Vec::new()));
    let mut facts = Scripted::default();
    facts.prs.insert(
        String::from("A"),
        PrFacts {
            open: false,
            merged: true,
            checks: Some(true),
            head: Some(String::from("abc123")),
            number: Some(1),
            ..Default::default()
        },
    );
    let calls = Arc::new(Mutex::new(Vec::new()));
    let worker = fixture.worker(
        Arc::new(facts),
        forge,
        config(shprd_core::config::MergePolicy::Ask),
        recording_start(Arc::clone(&calls)),
    );

    let report = worker.tick().expect("the pass ran");
    assert_eq!(report.steps.len(), 1, "{:?}", report.steps);
    let step = &report.steps[0];
    assert_eq!(step.action, "mark_landed");
    assert!(step.ok, "{step:?}");
    assert!(step.seq.is_some(), "the write is named: {step:?}");
    assert_eq!(
        fixture.state().tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Integrated)
    );

    // The state after the pass holds the landing, so a second pass has nothing
    // to mark.
    let again = worker.tick().expect("the second pass ran");
    assert!(again.steps.is_empty(), "{:?}", again.steps);
}

#[test]
fn a_task_that_already_landed_is_never_landed_again() {
    // The chat-tail shape: the task landed, and every later pass must plan
    // nothing for it, open no pull request and record nothing.
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    let next = log.len() as u64 + 10;
    log.push(ev(
        next,
        EventKind::TaskLanded {
            task: String::from("A"),
            base: String::from("main"),
            head: String::from("abc123"),
            number: Some(1),
            outcome: shprd_core::event::LandOutcome::Merged,
        },
    ));
    let fixture = Fixture::new(log);
    let forge = Arc::new(SharedFake::new(vec![]));
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        forge.clone(),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    for _ in 0..3 {
        let report = worker.tick().expect("the pass ran");
        assert!(
            report.steps.iter().all(|step| step.action != "land"),
            "{:?}",
            report.steps
        );
    }
    // The release pull request's gate may look at the forge (a read); landing
    // never touches it.
    let writes: Vec<String> = forge
        .calls()
        .into_iter()
        .filter(|call| !call.starts_with("find_open"))
        .collect();
    assert!(writes.is_empty(), "{writes:?}");
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|e| matches!(e.kind, EventKind::TaskLanded { .. }))
            .count(),
        1
    );
}

/// A facts source that records every task the forge is asked about.
#[derive(Default)]
struct CountingFacts {
    asked: Mutex<Vec<String>>,
}

impl FactsSource for CountingFacts {
    fn pr(&self, task: &shprd_core::state::Task, _state: &RunState) -> Option<PrFacts> {
        self.asked.lock().expect("lock").push(task.id.clone());
        None
    }

    fn live(&self, _state: &RunState) -> BTreeSet<String> {
        BTreeSet::new()
    }
}

#[test]
fn a_pass_never_asks_the_forge_about_an_integrated_task() {
    // NC6: a landed task has no pull request question left, so the pass's
    // forge reading skips it (it cost a `gh pr list` every pass for ever).
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    let next = log.len() as u64 + 10;
    log.push(ev(
        next,
        EventKind::TaskLanded {
            task: String::from("A"),
            base: String::from("main"),
            head: String::from("abc123"),
            number: Some(1),
            outcome: shprd_core::event::LandOutcome::Merged,
        },
    ));
    let fixture = Fixture::new(log);
    assert_eq!(
        fixture.state().tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Integrated)
    );
    let facts = Arc::new(CountingFacts::default());
    let worker = fixture.worker(
        facts.clone(),
        Arc::new(SharedFake::new(vec![])),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.tick().expect("the pass ran");
    let asked = facts.asked.lock().expect("lock").clone();
    assert!(!asked.contains(&String::from("A")), "{asked:?}");
}

#[test]
fn a_landing_closes_the_landed_tasks_worker_tab_and_no_others() {
    // A landed task's worker tab stayed open with its agent done (the M9 gate's
    // "also noticed"): nothing closed it, the way a verdict closes the reviewer's.
    // The closer is asked for the task that landed and for nobody else — a pass
    // that also starts another task leaves that task's tab alone.
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    log.push(added(7, "B"));
    let fixture = Fixture::new(log);
    let mut facts = Scripted::default();
    // The forge says the pull request is already merged: the pass records the
    // landing it made outside shprd, which is a landing all the same.
    facts.prs.insert(
        String::from("A"),
        PrFacts {
            open: false,
            merged: true,
            checks: Some(true),
            head: Some(String::from("abc123")),
            number: Some(1),
            ..Default::default()
        },
    );
    let closed = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&closed);
    let close_worker: shprd_server::WorkerCloser = Arc::new(move |_repo: &Path, task: &str| {
        recorded
            .lock()
            .map_err(|_| String::from("the call log is poisoned"))?
            .push(task.to_string());
        Ok(())
    });
    let mut worker = fixture.worker(
        Arc::new(facts),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.close_worker = Some(close_worker);

    let report = worker.tick().expect("the pass ran");

    assert_eq!(
        report
            .steps
            .iter()
            .map(|step| format!("{}:{}", step.action, step.task))
            .collect::<Vec<_>>(),
        vec![String::from("mark_landed:A"), String::from("start:B")],
        "{report:?}"
    );
    assert_eq!(
        fixture.state().tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Integrated),
        "A landed"
    );
    let called = closed.lock().expect("the call log");
    assert_eq!(
        *called,
        vec![String::from("A")],
        "only the landed task's tab is closed: B's is still in use"
    );
}

#[test]
fn a_pull_request_merged_outside_shprd_runs_after_land_with_the_base_tip_not_the_task_head() {
    // SHP-9's pull request was merged on the forge into a base the task's head
    // was stale against; after_land got the task's own head, and a self-update
    // installed a build without everything the merge brought in. The hook now
    // gets the commit the base branch is at on the forge, and that branch.
    shprd_server::after_land::set_debounce_for_test(Duration::from_millis(0));
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    let fixture = Fixture::new(log);
    let out = fixture.repo.parent().expect("parent").join("hook.out");
    let repo = fixture.repo.as_path();
    git_in(repo, &["init", "-b", "main"]);
    git_in(repo, &["commit", "--allow-empty", "-m", "base"]);
    let origin = fixture.repo.parent().expect("parent").join("origin.git");
    git_in(
        repo,
        &[
            "init",
            "--bare",
            "-b",
            "main",
            &origin.display().to_string(),
        ],
    );
    git_in(
        repo,
        &["remote", "add", "origin", &origin.display().to_string()],
    );
    git_in(repo, &["push", "-q", "origin", "main"]);
    let stale = git_in(repo, &["rev-parse", "HEAD"]).trim().to_string();
    // The forge merges the pull request: origin's main moves, this clone's does not.
    let other = fixture.repo.parent().expect("parent").join("other");
    git_in(
        repo,
        &[
            "clone",
            "-q",
            &origin.display().to_string(),
            &other.display().to_string(),
        ],
    );
    git_in(
        &other,
        &["commit", "--allow-empty", "-m", "merge of the pull request"],
    );
    git_in(&other, &["push", "-q", "origin", "main"]);
    let merged = git_in(&other, &["rev-parse", "HEAD"]).trim().to_string();
    assert_ne!(stale, merged);
    std::fs::write(
        repo.join(".shprd").join("config.toml"),
        format!(
            "[hooks]\nafter_land = \"printf '%s %s %s' \\\"$SHPRD_LANDED_TASK\\\" \\\"$SHPRD_LANDED_COMMIT\\\" \\\"$SHPRD_INTEGRATION_BRANCH\\\" > {}\"\n",
            out.display()
        ),
    )
    .expect("write the hook");
    let mut facts = Scripted::default();
    facts.prs.insert(
        String::from("A"),
        PrFacts {
            open: false,
            merged: true,
            checks: Some(true),
            head: Some(String::from("abc123")),
            number: Some(1),
            ..Default::default()
        },
    );
    let worker = fixture.worker(
        Arc::new(facts),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );

    worker.tick().expect("the pass ran");

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !out.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let seen = std::fs::read_to_string(&out).expect("the hook ran");
    assert_eq!(seen, format!("A {merged} main"), "never the head abc123");
}

#[test]
fn a_failing_step_does_not_stop_the_loop() {
    // The loop's own property: a step that fails is logged and the next pass
    // runs anyway. Every start here fails, so the only thing that can make the
    // count grow is the loop carrying on past the failure.
    let fixture = Fixture::new(vec![started(), added(2, "A")]);
    let forge: SharedForge = Arc::new(NoForge);
    let facts = Arc::new(Scripted::default());
    let attempts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&attempts);
    let start: shprd_server::Starter = Arc::new(move |_repo: &Path, _task: &str| {
        seen.fetch_add(1, Ordering::SeqCst);
        Err(String::from("no agent CLI is installed"))
    });
    let worker = Arc::new(fixture.worker(
        facts,
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        start,
    ));
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async {
        // Stop once a second attempt is seen, with a generous ceiling: a pass
        // reads git, so a loaded CI machine can take far longer than 200 ms.
        let watched = Arc::clone(&attempts);
        let stop = async move {
            for _ in 0..600 {
                if watched.load(Ordering::SeqCst) > 1 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tick::run(worker, Duration::from_millis(10), None, stop).await;
    });
    assert!(
        attempts.load(Ordering::SeqCst) > 1,
        "the loop stopped on its first failing pass"
    );
}

#[test]
fn two_passes_never_overlap() {
    // A start that takes a while: without the single-flight permit two passes
    // would be inside it at once, and the counter below would see 2.
    let fixture = Fixture::new(vec![started(), added(2, "A")]);
    let forge: SharedForge = Arc::new(NoForge);
    let facts = Arc::new(Scripted::default());
    let inside = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&inside);
    let high = Arc::clone(&peak);
    let start: shprd_server::Starter = Arc::new(move |_repo: &Path, task: &str| {
        let now = seen.fetch_add(1, Ordering::SeqCst) + 1;
        high.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(60));
        seen.fetch_sub(1, Ordering::SeqCst);
        Ok(format!("started {task}"))
    });
    let worker = Arc::new(fixture.worker(
        facts,
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        start,
    ));
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async {
        let stop = async {
            tokio::time::sleep(Duration::from_millis(400)).await;
        };
        tick::run(worker, Duration::from_millis(5), None, stop).await;
    });
    assert_eq!(
        peak.load(Ordering::SeqCst),
        1,
        "two passes ran their steps at the same time"
    );
}

#[test]
fn the_loop_waits_for_the_pass_in_flight_before_it_returns() {
    // NS31: the service removes its record and releases its lock once the loop
    // returns, so the loop must not return under a pass still running.
    let fixture = Fixture::new(vec![started(), added(2, "A")]);
    let forge: SharedForge = Arc::new(NoForge);
    let inside = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&inside);
    let start: shprd_server::Starter = Arc::new(move |_repo: &Path, task: &str| {
        seen.store(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(600));
        seen.store(2, Ordering::SeqCst);
        Ok(format!("started {task}"))
    });
    let worker = Arc::new(fixture.worker(
        Arc::new(Scripted::default()),
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        start,
    ));
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let watched = Arc::clone(&inside);
    runtime.block_on(async {
        // Stop as soon as the start is inside its sleep.
        let stop = async move {
            for _ in 0..600 {
                if watched.load(Ordering::SeqCst) == 1 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tick::run(worker, Duration::from_secs(60), None, stop).await;
    });
    assert_eq!(
        inside.load(Ordering::SeqCst),
        2,
        "the loop returned while a pass was still running"
    );
}

#[test]
fn the_running_loop_takes_a_new_tick_interval_without_a_restart() {
    // Bug 4 of the M10 gate at the loop, not just the pass: the loop sleeps what
    // the last pass answered, so a `tasks.tick_secs` written while the service
    // is up changes how soon the next pass comes. The fixture's first passes are
    // a second apart; the settings then name one second, and the count over a
    // fixed wall-clock window has to fall.
    let fixture = Fixture::new(vec![started(), added(2, "A")]);
    let forge: SharedForge = Arc::new(NoForge);
    let attempts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&attempts);
    let start: shprd_server::Starter = Arc::new(move |_repo: &Path, _task: &str| {
        seen.fetch_add(1, Ordering::SeqCst);
        Err(String::from("no agent CLI is installed"))
    });
    let worker = Arc::new(fixture.worker(
        Arc::new(Scripted::default()),
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        start,
    ));
    // The person's answer, written before the loop starts: one second, not the
    // fifteen the service would have started with.
    fixture.settings("version = 1\n\n[tasks]\ntick_secs = 1\n");
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async {
        let stop = async {
            tokio::time::sleep(Duration::from_millis(2_500)).await;
        };
        // Started with a minute between passes: without reading the setting the
        // loop would run once and stop, so a count above one is the proof.
        tick::run(worker, Duration::from_secs(60), None, stop).await;
    });
    assert!(
        attempts.load(Ordering::SeqCst) > 1,
        "the loop kept the interval it started with instead of the setting: {} pass(es)",
        attempts.load(Ordering::SeqCst)
    );
}

/// A fallback host a test scripts: the facts it hands in and the calls it saw.
#[derive(Default)]
struct ScriptedFallback {
    /// The live agents and their cuts.
    agents: Vec<AgentFacts>,
    /// Every nudge the ladder sent.
    nudges: Arc<Mutex<Vec<String>>>,
    /// Every backup the ladder started.
    backups: Arc<Mutex<Vec<String>>>,
    /// Programs installed here.
    installed: BTreeSet<String>,
    /// Programs signed in here.
    signed_in: BTreeSet<String>,
    /// How many times the sign-in probes were run.
    probes: Arc<Mutex<u32>>,
}

impl FallbackSource for ScriptedFallback {
    fn agents(&self, _state: &RunState) -> Vec<AgentFacts> {
        self.agents.clone()
    }

    fn installed(&self) -> BTreeSet<String> {
        self.installed.clone()
    }

    fn sign_ins(&self, _lines: &[String]) -> shprd_watch::fallback::SignIns {
        *self.probes.lock().unwrap() += 1;
        shprd_watch::fallback::SignIns {
            signed_in: self.signed_in.clone(),
            unverified: BTreeSet::new(),
            signed_out: BTreeSet::new(),
        }
    }

    fn nudge(&self, task: &str, agent: &str, text: &str) -> Result<String, String> {
        self.nudges
            .lock()
            .map_err(|_| String::from("the call log is poisoned"))?
            .push(format!("{task}/{agent}: {text}"));
        Ok(format!("told {agent} to carry on"))
    }

    fn backup(
        &self,
        task: &str,
        attempt: u32,
        from: &str,
        to: &str,
        brief: &str,
    ) -> Result<String, String> {
        self.backups
            .lock()
            .map_err(|_| String::from("the call log is poisoned"))?
            .push(format!("{task} a{attempt} {from}->{to}: {brief}"));
        Ok(format!("started {to} on {task}"))
    }
}

/// The log of one task `A` with its first attempt spawned.
fn spawned_task() -> Fixture {
    Fixture::new(vec![
        started(),
        added(2, "A"),
        ev(
            3,
            EventKind::Spawned {
                task: String::from("A"),
                attempt: 1,
                agent: String::from("claude"),
                model: None,
                worktree: String::from("/wt/A"),
                branch: String::from("shprd/r1/A"),
            },
        ),
    ])
}

/// One live worker's facts with a cut `kind` seen `age_ms` ago.
fn cut_facts(kind: ErrorKind, tries: u32, age_ms: u64, role: Role) -> AgentFacts {
    AgentFacts {
        task: String::from("A"),
        attempt: 1,
        agent: String::from("claude"),
        model: None,
        role,
        working: false,
        cut: Some(Cut {
            id: String::from("cut-1"),
            kind,
            message: String::from("the provider said so"),
            at_ms: SystemClock.now_ms().saturating_sub(age_ms),
            resets_at_ms: None,
            tries,
        }),
        handover: Handover {
            title: String::from("task A"),
            where_: String::from("/wt/A"),
            branch: Some(String::from("shprd/r1/A")),
            commits: String::from("abc123 first"),
            changes: String::from(" M src/a.rs"),
            chat_tail: String::from("agent: I am halfway"),
        },
    }
}

/// A pass over one task whose worker's turn a provider cut off.
fn ladder_pass(source: ScriptedFallback) -> (Fixture, Worker, Arc<Mutex<Vec<String>>>) {
    let nudges = Arc::clone(&source.nudges);
    let backups = Arc::clone(&source.backups);
    let fixture = spawned_task();
    let mut config = config(shprd_core::config::MergePolicy::Ask);
    config.roster.workers = vec![String::from("claude"), String::from("codex")];
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config,
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.fallback = Some(Arc::new(source));
    let _ = (nudges, backups);
    (fixture, worker, Arc::new(Mutex::new(Vec::new())))
}

#[test]
fn a_cut_is_nudged_once_when_its_wait_is_up() {
    let source = ScriptedFallback {
        agents: vec![cut_facts(ErrorKind::Overloaded, 1, 120_000, Role::Worker)],
        installed: BTreeSet::from([String::from("claude"), String::from("codex")]),
        signed_in: BTreeSet::from([String::from("claude"), String::from("codex")]),
        ..ScriptedFallback::default()
    };
    let nudges = Arc::clone(&source.nudges);
    let (fixture, worker, _) = ladder_pass(source);
    let report = worker.tick().expect("the pass ran");
    let step = report
        .steps
        .iter()
        .find(|step| step.action == "nudge")
        .expect("a nudge");
    assert!(step.ok, "{step:?}");
    assert_eq!(nudges.lock().unwrap().len(), 1);
    assert!(nudges.lock().unwrap()[0].contains("cut off by the model's provider"));
    let events = fixture.events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event.kind, EventKind::Nudged { .. })),
        "the nudge is in the ledger"
    );

    // A second pass reads the ledger and sends nothing more for this cut.
    let report = worker.tick().expect("the second pass ran");
    assert!(
        report.steps.iter().all(|step| step.action != "nudge"),
        "a recorded nudge is not sent twice: {report:?}"
    );
    assert_eq!(nudges.lock().unwrap().len(), 1);
}

/// The coordinator's facts: filed under its own id, with no task behind it.
fn coordinator_facts(kind: ErrorKind, tries: u32, age_ms: u64) -> AgentFacts {
    let mut fact = cut_facts(kind, tries, age_ms, Role::Coordinator);
    fact.task = String::from(shprd_watch::fallback::COORDINATOR_TASK);
    fact.attempt = 0;
    fact.handover = Handover::default();
    fact
}

/// MA16: a coordinator whose only cut is older than the stale window does not
/// run the sign-in probes (which launch every CLI), and is not nudged.
#[test]
fn a_stale_cut_does_not_turn_the_sign_in_probes_on() {
    let source = ScriptedFallback {
        agents: vec![coordinator_facts(
            ErrorKind::Overloaded,
            1,
            shprd_watch::fallback::STALE_CUT_MS + 60_000,
        )],
        installed: BTreeSet::from([String::from("claude"), String::from("codex")]),
        signed_in: BTreeSet::from([String::from("claude"), String::from("codex")]),
        ..ScriptedFallback::default()
    };
    let probes = Arc::clone(&source.probes);
    let nudges = Arc::clone(&source.nudges);
    let (_fixture, worker, _) = ladder_pass(source);
    worker.tick().expect("the pass ran");
    assert_eq!(*probes.lock().unwrap(), 0, "no probe for an old cut");
    assert!(nudges.lock().unwrap().is_empty());
}

/// NA16: a coordinator cut on a passing error is nudged once, with no task
/// event, and a lasting one is one card on the board.
#[test]
fn a_cut_coordinator_is_nudged_once_and_a_spent_one_is_a_card() {
    let source = ScriptedFallback {
        agents: vec![coordinator_facts(ErrorKind::Overloaded, 1, 120_000)],
        installed: BTreeSet::from([String::from("claude"), String::from("codex")]),
        signed_in: BTreeSet::from([String::from("claude"), String::from("codex")]),
        ..ScriptedFallback::default()
    };
    let nudges = Arc::clone(&source.nudges);
    let (fixture, worker, _) = ladder_pass(source);
    let report = worker.tick().expect("the pass ran");
    assert!(
        report
            .steps
            .iter()
            .any(|step| step.action == "nudge" && step.ok),
        "{report:?}"
    );
    assert_eq!(nudges.lock().unwrap().len(), 1);
    assert!(nudges.lock().unwrap()[0].starts_with("coordinator/claude"));
    worker.tick().expect("the second pass ran");
    assert_eq!(nudges.lock().unwrap().len(), 1, "the same cut is told once");
    assert!(
        fixture
            .events()
            .iter()
            .all(|event| !matches!(event.kind, EventKind::Nudged { .. })),
        "the coordinator is no task: no task event"
    );

    let source = ScriptedFallback {
        agents: vec![coordinator_facts(ErrorKind::Quota, 1, 0)],
        installed: BTreeSet::from([String::from("claude"), String::from("codex")]),
        signed_in: BTreeSet::from([String::from("claude"), String::from("codex")]),
        ..ScriptedFallback::default()
    };
    let (fixture, worker, _) = ladder_pass(source);
    worker.tick().expect("the pass ran");
    worker.tick().expect("the second pass ran");
    let cards: Vec<_> = fixture
        .events()
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::Escalated {
                task: None, body, ..
            } if body.starts_with("The coordinator") => Some(body),
            _ => None,
        })
        .collect();
    assert_eq!(cards.len(), 1, "one card, not one per pass: {cards:?}");
}

#[test]
fn the_worker_roles_fallback_list_is_the_ladder_it_walks() {
    let source = ScriptedFallback {
        agents: vec![cut_facts(ErrorKind::Quota, 1, 0, Role::Worker)],
        installed: BTreeSet::from([
            String::from("claude"),
            String::from("codex"),
            String::from("pi"),
        ]),
        signed_in: BTreeSet::from([
            String::from("claude"),
            String::from("codex"),
            String::from("pi"),
        ]),
        ..ScriptedFallback::default()
    };
    let backups = Arc::clone(&source.backups);
    let (fixture, worker, _) = ladder_pass(source);
    // The person named pi; the configured workers are claude and codex.
    let dir = fixture.home.join(".config").join("shprd");
    std::fs::create_dir_all(&dir).expect("the settings directory");
    std::fs::write(
        dir.join("settings.toml"),
        "[roles.worker]\nfallback = [\"pi\"]\n",
    )
    .expect("the settings file");
    let report = worker.tick().expect("the pass ran");
    assert!(
        report.steps.iter().any(|step| step.action == "backup"),
        "{report:?}"
    );
    assert!(
        backups.lock().unwrap()[0].contains("claude->pi"),
        "the role's list is walked before the configured workers: {:?}",
        backups.lock().unwrap()
    );
}

#[test]
fn a_cut_worker_moves_to_the_next_program_line() {
    let all = || {
        BTreeSet::from([
            String::from("claude"),
            String::from("codex"),
            String::from("pi"),
        ])
    };
    let source = ScriptedFallback {
        agents: vec![cut_facts(ErrorKind::Quota, 1, 0, Role::Worker)],
        installed: all(),
        signed_in: all(),
        ..ScriptedFallback::default()
    };
    let backups = Arc::clone(&source.backups);
    let (fixture, worker, _) = ladder_pass(source);
    // The worker's lines, in order: claude, then pi, then codex. The task runs
    // claude, so it moves to the next line (pi), not to the first installed one.
    let dir = fixture.home.join(".config").join("shprd");
    std::fs::create_dir_all(&dir).expect("the settings directory");
    std::fs::write(
        dir.join("settings.toml"),
        "[roles.worker]\nagent = \"claude\"\nagents = [\"pi\", \"codex\"]\n",
    )
    .expect("the settings file");
    let report = worker.tick().expect("the pass ran");
    assert!(
        report.steps.iter().any(|step| step.action == "backup"),
        "{report:?}"
    );
    assert!(
        backups.lock().unwrap()[0].contains("claude->pi"),
        "the next line takes over: {:?}",
        backups.lock().unwrap()
    );
}

#[test]
fn a_task_is_backed_up_once_and_never_to_its_own_program() {
    let source = ScriptedFallback {
        agents: vec![cut_facts(ErrorKind::Quota, 1, 0, Role::Worker)],
        installed: BTreeSet::from([String::from("claude"), String::from("codex")]),
        signed_in: BTreeSet::from([String::from("claude"), String::from("codex")]),
        ..ScriptedFallback::default()
    };
    let backups = Arc::clone(&source.backups);
    let (fixture, worker, _) = ladder_pass(source);
    let report = worker.tick().expect("the pass ran");
    let step = report
        .steps
        .iter()
        .find(|step| step.action == "backup")
        .expect("a backup");
    assert!(step.ok, "{step:?}");
    // The fallback list starts with the program already running, so codex
    // takes over.
    assert!(backups.lock().unwrap()[0].contains("claude->codex"));
    assert!(backups.lock().unwrap()[0].contains("<shprd-backup"));
    let events = fixture.events();
    let backup = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::Backup {
                from_agent,
                to_agent,
                worktree,
                branch,
                started,
                ..
            } => Some((
                from_agent.clone(),
                to_agent.clone(),
                worktree.clone(),
                branch.clone(),
                *started,
            )),
            _ => None,
        })
        .expect("the backup is in the ledger");
    assert_eq!(
        backup,
        (
            String::from("claude"),
            String::from("codex"),
            String::from("/wt/A"),
            String::from("shprd/r1/A"),
            true
        )
    );

    // One per task: the next pass does not hand over again.
    let report = worker.tick().expect("the second pass ran");
    assert!(
        report.steps.iter().all(|step| step.action != "backup"),
        "a task is backed up once: {report:?}"
    );
    assert_eq!(backups.lock().unwrap().len(), 1);
}

#[test]
fn a_reviewer_is_never_nudged() {
    let source = ScriptedFallback {
        agents: vec![cut_facts(ErrorKind::Overloaded, 1, 120_000, Role::Reviewer)],
        installed: BTreeSet::from([String::from("claude"), String::from("codex")]),
        signed_in: BTreeSet::from([String::from("claude"), String::from("codex")]),
        ..ScriptedFallback::default()
    };
    let nudges = Arc::clone(&source.nudges);
    let (_fixture, worker, _) = ladder_pass(source);
    let report = worker.tick().expect("the pass ran");
    assert!(
        report.steps.iter().all(|step| step.action != "nudge"),
        "{report:?}"
    );
    assert!(nudges.lock().unwrap().is_empty());
}

#[test]
fn a_cut_with_no_backup_asks_the_person_once() {
    let source = ScriptedFallback {
        agents: vec![cut_facts(ErrorKind::Quota, 1, 0, Role::Worker)],
        // The only fallback is the program already running.
        installed: BTreeSet::from([String::from("claude")]),
        signed_in: BTreeSet::from([String::from("claude")]),
        ..ScriptedFallback::default()
    };
    let backups = Arc::clone(&source.backups);
    let (fixture, worker, _) = ladder_pass(source);
    let report = worker.tick().expect("the pass ran");
    let step = report
        .steps
        .iter()
        .find(|step| step.action == "give_up")
        .expect("a give-up");
    assert!(step.ok, "{step:?}");
    assert!(backups.lock().unwrap().is_empty());
    let events = fixture.events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event.kind, EventKind::ProviderGaveUp { .. }))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event.kind, EventKind::Escalated { .. }))
    );

    let report = worker.tick().expect("the second pass ran");
    assert!(
        report.steps.iter().all(|step| step.action != "give_up"),
        "a give-up is recorded once: {report:?}"
    );
}

/// Writes the findings file a reviewer for `task` attempt 1 wrote, backdated so
/// a pass trusts it without waiting out the settle window.
fn write_findings(fixture: &Fixture, task: &str, body: &str) {
    write_findings_for_attempt(fixture, task, 1, body);
}

/// [`write_findings`] for one named attempt.
fn write_findings_for_attempt(fixture: &Fixture, task: &str, attempt: u32, body: &str) {
    let path = shprd_core::review::findings_path(&fixture.reviews(), "r1", task, attempt);
    std::fs::create_dir_all(path.parent().expect("a packet folder")).expect("mkdir the packet");
    std::fs::write(&path, body).expect("write the findings");
    let file = std::fs::File::options()
        .write(true)
        .open(&path)
        .expect("open the findings");
    file.set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
        .expect("backdate the findings");
}

/// A fixture whose one task handed in and whose review was requested.
fn handed_in_and_reviewed() -> Fixture {
    let mut log = vec![started(), added(2, "A")];
    log.extend(handed_in(3));
    log.push(ev(
        5,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 1,
            reviewer: String::from("codex"),
            degraded: false,
            note: None,
            head: None,
        },
    ));
    Fixture::new(log)
}

/// NS4: a findings file that predates the review request (left by an earlier
/// review, or planted by the worker) is not this review's verdict.
#[test]
fn a_findings_file_older_than_the_review_request_is_not_its_verdict() {
    let mut log = vec![started(), added(2, "A")];
    log.extend(handed_in(3));
    log.push(ev(
        5,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 1,
            reviewer: String::from("codex"),
            degraded: false,
            note: None,
            head: None,
        },
    ));
    let fixture = Fixture::new(log);
    // The file stands from before the request (the log stamps it with now).
    let path = shprd_core::review::findings_path(&fixture.reviews(), "r1", "A", 1);
    std::fs::create_dir_all(path.parent().expect("a packet folder")).expect("mkdir the packet");
    std::fs::write(&path, "[]").expect("plant the findings");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .expect("open the findings")
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(30))
        .expect("backdate the findings");
    let worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );
    let report = worker.tick().expect("the pass ran");
    assert!(
        report.steps.iter().all(|step| step.action != "verdict"),
        "a planted pass is not decided: {report:?}"
    );
    let state = fixture.state();
    let task = state.tasks.get("A").expect("the task");
    assert_ne!(task.status, shprd_core::state::TaskStatus::Passed);
}

#[test]
fn a_reviewers_findings_file_is_decided_once_by_the_pass() {
    // Bug 1 of the M9 gate: the service only ever started reviewers, so a
    // service-only run sat at "In review" for ever. The pass decides the file
    // the reviewer wrote, through the same decision the verdict verb makes.
    let fixture = handed_in_and_reviewed();
    write_findings(&fixture, "A", "[]");
    let worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );

    let first = worker.tick().expect("the pass ran");
    assert_eq!(first.steps.len(), 1, "{:?}", first.steps);
    assert_eq!(first.steps[0].action, "verdict", "{:?}", first.steps);
    assert!(first.steps[0].ok, "{:?}", first.steps);
    assert!(first.steps[0].seq.is_some(), "the write is named");
    let state = fixture.state();
    let task = state.tasks.get("A").expect("the task");
    assert_eq!(
        task.status,
        shprd_core::state::TaskStatus::Passed,
        "a clean review passes"
    );
    let gate = task
        .attempts
        .last()
        .expect("an attempt")
        .gates
        .iter()
        .find(|gate| gate.gate == "review")
        .expect("a review gate");
    assert!(gate.passed);
    let source = gate.source.as_ref().expect("the verdict is proven");
    assert_eq!(source.reviewer, "codex");
    assert!(source.request_seq > 0, "it answers the request");

    // The recorded gate is what stops the next pass deciding it again; what it
    // plans instead is the landing, which is the next step of the loop.
    let second = worker.tick().expect("the second pass ran");
    assert!(
        second.steps.iter().all(|step| step.action != "verdict"),
        "{:?}",
        second.steps
    );
    let gates = fixture
        .events()
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                EventKind::GatePassed { task, gate, .. } | EventKind::GateFailed { task, gate, .. }
                    if task == "A" && gate == "review"
            )
        })
        .count();
    assert_eq!(gates, 1, "one verdict, not one per pass");
}

/// SHP-83: a reviewer that wrote a valid `findings.json` and then sat open at
/// its prompt (pi does) is decided by the pass once the file settles, and its
/// still-open tab is closed by the verdict; the pass never waits for the pane to
/// exit.
#[test]
fn a_reviewer_that_wrote_findings_and_stays_open_is_decided_and_closed() {
    let fixture = handed_in_and_reviewed();
    // The file the reviewer wrote after the request, at its real mtime: the pass
    // must wait out the settle window and then decide, not wait for an exit.
    let path = shprd_core::review::findings_path(&fixture.reviews(), "r1", "A", 1);
    std::fs::create_dir_all(path.parent().expect("a packet folder")).expect("mkdir the packet");
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(&path, "[]").expect("write the findings");
    std::thread::sleep(shprd_core::review::FINDINGS_SETTLE + Duration::from_millis(200));

    // The reviewer's tab: open until the pass closes it. Nothing here ever makes
    // it exit by itself.
    let open = Arc::new(Mutex::new(true));
    let tab = Arc::clone(&open);
    let mut worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );
    worker.close_reviewer = Some(Arc::new(move |_repo: &Path, task: &str, attempt: u32| {
        assert_eq!((task, attempt), ("A", 1));
        *tab.lock().expect("the tab lock") = false;
        Ok(())
    }));

    let report = worker.tick().expect("the pass ran");
    assert!(
        report
            .steps
            .iter()
            .any(|step| step.action == "verdict" && step.ok),
        "{:?}",
        report.steps
    );
    let state = fixture.state();
    assert_eq!(
        state.tasks.get("A").expect("the task").status,
        shprd_core::state::TaskStatus::Passed
    );
    assert!(
        !*open.lock().expect("the tab lock"),
        "the verdict closed the reviewer's open tab"
    );
}

#[test]
fn a_blocking_finding_fails_the_review_and_sends_the_task_back() {
    let fixture = handed_in_and_reviewed();
    write_findings(
        &fixture,
        "A",
        r#"[{"severity":"critical","title":"it deletes the file","detail":"do not"}]"#,
    );
    let worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );

    let report = worker.tick().expect("the pass ran");
    assert_eq!(report.steps.len(), 1, "{report:?}");
    assert_eq!(report.steps[0].action, "verdict");
    assert!(report.steps[0].ok, "{report:?}");
    let state = fixture.state();
    assert_eq!(
        state.tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Failed),
        "a blocking finding fails the attempt"
    );
    assert!(
        state.tasks["A"]
            .attempts
            .last()
            .expect("an attempt")
            .gates
            .iter()
            .any(|gate| gate.gate == "review" && !gate.passed),
        "a failed review gate was recorded"
    );
    // Two rounds are allowed, so the first failure sends the task back without
    // asking a person.
    assert!(
        !state
            .escalations
            .iter()
            .any(|escalation| escalation.task.as_deref() == Some("A")),
        "one failed round is not an escalation"
    );
}

/// A review gate failure with one major finding, as the engine records it.
fn review_failed(seq: u64, id: &str, attempt: u32, request_seq: u64) -> Event {
    ev(
        seq,
        EventKind::GateFailed {
            task: id.to_string(),
            attempt,
            gate: String::from("review"),
            findings: vec![shprd_core::event::Finding {
                severity: shprd_core::event::Severity::Major,
                title: String::from("the retry loses the batch"),
                location: Some(String::from("src/calc.py:12")),
                detail: String::from("the second batch is dropped"),
            }],
            source: Some(ReviewSource {
                reviewer: String::from("codex"),
                findings_sha256: String::from(
                    "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                ),
                request_seq,
            }),
        },
    )
}

/// A task whose review failed on attempt 1 and again on attempt 2: its two
/// rounds are spent, and nothing recorded the card the second failure owes.
fn two_spent_rounds() -> Fixture {
    let mut log = vec![started(), added(2, "A")];
    log.extend(handed_in(3));
    log.push(ev(
        5,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 1,
            reviewer: String::from("codex"),
            degraded: false,
            note: None,
            head: None,
        },
    ));
    log.push(review_failed(6, "A", 1, 5));
    log.extend(handed_in_attempt(7, 2));
    log.push(ev(
        9,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 2,
            reviewer: String::from("codex"),
            degraded: false,
            note: None,
            head: None,
        },
    ));
    log.push(review_failed(10, "A", 2, 9));
    Fixture::new(log)
}

#[test]
fn an_exhausted_review_puts_one_card_in_the_state() {
    // Bug 2 of the M9 gate, the second half: a review that spent its rounds must
    // ask the person under the service's own pass, with no coordinator to tell
    // and no orchestrator to type anything.
    let fixture = two_spent_rounds();
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );

    let report = worker.tick().expect("the pass ran");
    assert_eq!(report.steps.len(), 1, "{report:?}");
    assert_eq!(report.steps[0].action, "escalate");
    assert!(report.steps[0].ok, "{report:?}");
    let seq = report.steps[0].seq.expect("the write is named");
    let event = fixture
        .events()
        .into_iter()
        .find(|event| event.seq == seq)
        .expect("the escalation is in the log");
    assert_eq!(event.actor, Actor::Engine, "the engine records the card");

    let state = fixture.state();
    let snapshot = shprd_server::snapshot::snapshot(&state, 1_700_000_000_000);
    assert_eq!(snapshot.needs.len(), 1, "{:?}", snapshot.needs);
    let card = &snapshot.needs[0];
    assert_eq!(card.task.as_deref(), Some("A"));
    assert!(
        card.body.contains("the retry loses the batch"),
        "the card says what failed: {}",
        card.body
    );
    for choice in ["retry with another round", "take it as it is", "drop it"] {
        assert!(card.body.contains(choice), "{}", card.body);
    }

    // One card per failure: a second pass says nothing and adds nothing.
    let again = worker.tick().expect("the second pass ran");
    assert!(again.steps.is_empty(), "{again:?}");
    let state = fixture.state();
    let snapshot = shprd_server::snapshot::snapshot(&state, 1_700_000_000_000);
    assert_eq!(snapshot.needs.len(), 1, "{:?}", snapshot.needs);
}

#[test]
fn a_retry_answer_makes_the_pass_send_the_task_back() {
    // The card's first choice is answered through the existing API —
    // `POST /api/asks/answer` records this `AskAnswered` — and the pass honours
    // it: one more round, spent by sending the task back.
    let fixture = two_spent_rounds();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    let start: shprd_server::Starter = Arc::new(move |repo: &Path, task: &str| {
        seen.lock()
            .map_err(|_| String::from("the call log is poisoned"))?
            .push(task.to_string());
        let path = repo.join(".shprd").join("events.jsonl");
        let mut log = EventLog::open(&path).map_err(|err| err.to_string())?;
        let attempt = RunState::fold(
            &EventLog::read_all(&path)
                .map_err(|err| err.to_string())?
                .events,
        )
        .map_err(|err| err.to_string())?
        .tasks
        .get(task)
        .map(|found| found.attempts.len() as u32 + 1)
        .unwrap_or(1);
        log.append(
            Actor::Engine,
            EventKind::Spawned {
                task: task.to_string(),
                attempt,
                agent: String::from("claude"),
                model: None,
                worktree: String::from("/wt/A"),
                branch: String::from("shprd/r1/A"),
            },
            &SystemClock,
        )
        .map_err(|err| err.to_string())?;
        Ok(format!("started {task} attempt {attempt}"))
    });
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Auto),
        start,
    );

    let first = worker.tick().expect("the first pass ran");
    assert_eq!(first.steps[0].action, "escalate", "{first:?}");

    append(
        &fixture,
        Actor::Human,
        EventKind::AskAnswered {
            task: String::from("A"),
            ask: shprd_core::gate::rounds_spent_ask(2),
            answer: String::from(shprd_core::gate::RETRY_CHOICE),
        },
    );

    let second = worker.tick().expect("the second pass ran");
    assert_eq!(second.steps.len(), 1, "{second:?}");
    assert_eq!(second.steps[0].action, "send_back", "{second:?}");
    assert_eq!(*calls.lock().expect("the call log"), vec!["A".to_string()]);

    // The card was about attempt 2, and the task is on attempt 3: the board
    // stops showing it, and the choices with it.
    let state = fixture.state();
    let snapshot = shprd_server::snapshot::snapshot(&state, 1_700_000_000_000);
    assert!(snapshot.needs.is_empty(), "{:?}", snapshot.needs);
    assert!(snapshot.asks.is_empty(), "{:?}", snapshot.asks);
}

#[test]
fn a_review_verdict_that_spends_the_rounds_leaves_one_card() {
    // The same card when the verdict is the pass's own decision: `gate::decide`
    // records it, and the pass must not add a second one beside it.
    let fixture = handed_in_and_reviewed();
    write_findings(
        &fixture,
        "A",
        r#"[{"severity":"critical","title":"it deletes the file","detail":"do not"}]"#,
    );
    let worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );

    // The first failing round is a send-back: no card yet.
    let first = worker.tick().expect("the pass ran");
    assert_eq!(first.steps[0].action, "verdict", "{first:?}");
    let state = fixture.state();
    let snapshot = shprd_server::snapshot::snapshot(&state, 1_700_000_000_000);
    assert!(
        snapshot.needs.is_empty(),
        "one round of two is not a card: {:?}",
        snapshot.needs
    );

    // The second attempt fails its review as well: the rounds are spent.
    let path = fixture.repo.join(".shprd").join("events.jsonl");
    let mut log = EventLog::open(&path).expect("open the log");
    log.append(
        Actor::Engine,
        EventKind::Spawned {
            task: String::from("A"),
            attempt: 2,
            agent: String::from("claude"),
            model: None,
            worktree: String::from("/wt/A"),
            branch: String::from("shprd/r1/A"),
        },
        &SystemClock,
    )
    .expect("attempt 2 spawns");
    log.append(
        Actor::Agent {
            id: String::from("claude"),
        },
        EventKind::Reported {
            task: String::from("A"),
            attempt: 2,
            status: ReportStatus::Completed,
            summary: String::from("done"),
            tests: Vec::new(),
            checks: vec![CheckReport {
                gate: String::from("tests"),
                command: String::from("cargo test"),
                exit_code: Some(0),
                output_tail: String::new(),
                pre_existing: None,
            }],
            changed_paths: Vec::new(),
            commit: Some(String::from("abc123")),
            skills_used: Vec::new(),
            proofs: Vec::new(),
        },
        &SystemClock,
    )
    .expect("attempt 2 hands in");
    log.append(
        Actor::Engine,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 2,
            reviewer: String::from("codex"),
            degraded: false,
            note: None,
            head: None,
        },
        &SystemClock,
    )
    .expect("attempt 2 is reviewed");
    write_findings_for_attempt(
        &fixture,
        "A",
        2,
        r#"[{"severity":"critical","title":"it deletes the file","detail":"do not"}]"#,
    );

    let second = worker.tick().expect("the second pass ran");
    assert_eq!(second.steps.len(), 1, "{second:?}");
    assert_eq!(second.steps[0].action, "verdict", "{second:?}");
    let state = fixture.state();
    let snapshot = shprd_server::snapshot::snapshot(&state, 1_700_000_000_000);
    assert_eq!(
        snapshot.needs.len(),
        1,
        "the last round asks once: {:?}",
        snapshot.needs
    );

    // The next pass makes the card answerable: the choices are an ask a board
    // answers through `POST /api/asks/answer`, and the card itself is not
    // written a second time.
    let third = worker.tick().expect("the third pass ran");
    assert_eq!(third.steps.len(), 1, "{third:?}");
    assert_eq!(third.steps[0].action, "escalate", "{third:?}");
    let state = fixture.state();
    let snapshot = shprd_server::snapshot::snapshot(&state, 1_700_000_000_000);
    assert_eq!(snapshot.needs.len(), 1, "one card: {:?}", snapshot.needs);
    assert_eq!(
        snapshot.asks.len(),
        1,
        "one answerable card: {:?}",
        snapshot.asks
    );
    assert_eq!(
        snapshot.asks[0].options,
        vec![
            String::from("retry with another round"),
            String::from("take it as it is"),
            String::from("drop it")
        ],
        "the card offers the person's choices"
    );
    let escalations = fixture
        .events()
        .into_iter()
        .filter(|event| matches!(event.kind, EventKind::Escalated { .. }))
        .count();
    assert_eq!(
        escalations, 1,
        "the card is written once, not once per pass"
    );

    // And then the run is as far as it goes: the decision is the person's.
    let fourth = worker.tick().expect("the fourth pass ran");
    assert!(fourth.steps.is_empty(), "{fourth:?}");
    let state = fixture.state();
    let snapshot = shprd_server::snapshot::snapshot(&state, 1_700_000_000_000);
    assert_eq!(snapshot.needs.len(), 1, "{:?}", snapshot.needs);
    assert_eq!(snapshot.asks.len(), 1, "{:?}", snapshot.asks);
}

#[test]
fn an_unreadable_findings_file_is_escalated_once_and_left_to_a_person() {
    let fixture = handed_in_and_reviewed();
    // Written after the request and left to settle for real: a future or
    // backdated mtime would read as rewritten after the card, or as older than
    // the request.
    let path = shprd_core::review::findings_path(&fixture.reviews(), "r1", "A", 1);
    std::fs::create_dir_all(path.parent().expect("a packet folder")).expect("mkdir the packet");
    std::fs::write(&path, "this is not the JSON array the packet asks for")
        .expect("write the findings");
    std::thread::sleep(shprd_core::review::FINDINGS_SETTLE + Duration::from_millis(300));
    let worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );

    // A fresh bad file is the reviewer's to rewrite: the watchdog has asked it,
    // and this pass waits out the grace before it says anything.
    let waiting = worker.tick().expect("the pass ran");
    assert!(waiting.steps.iter().all(|step| step.ok), "{waiting:?}");
    assert!(escalations(&fixture).is_empty(), "no card inside the grace");
    let path = shprd_core::review::findings_path(&fixture.reviews(), "r1", "A", 1);
    shprd_server::tick::backdate_bad_findings(
        &path,
        shprd_core::review::REWRITE_GRACE + Duration::from_secs(5),
    );

    let first = worker.tick().expect("the pass ran");
    assert_eq!(first.steps.len(), 1, "{first:?}");
    assert_eq!(first.steps[0].action, "verdict");
    assert!(first.steps[0].ok, "the escalation is the step's work");
    let recorded = escalations(&fixture);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert!(
        recorded[0]
            .1
            .starts_with("A: the reviewer's findings could not be read: "),
        "{recorded:?}"
    );
    assert_eq!(
        recorded[0].2,
        shprd_core::review::INVALID_FINDINGS_ACTION,
        "the person is told what to do"
    );

    // The escalation is the record: a person has been told, so the pass stops
    // deciding a file it cannot read.
    let second = worker.tick().expect("the second pass ran");
    assert!(second.steps.is_empty(), "{:?}", second.steps);
    assert_eq!(escalations(&fixture).len(), 1, "said once");
}

#[test]
fn the_concurrency_cap_is_read_from_the_settings_on_every_pass() {
    let fixture = Fixture::new(vec![started(), added(2, "A"), added(3, "B")]);
    let forge: SharedForge = Arc::new(NoForge);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let worker = Fixture::worker(
        &fixture,
        Arc::new(Scripted::default()),
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::clone(&calls)),
    );
    // One slot: only the first task by id starts. The closure records the call
    // but not the attempt, so both tasks are still queued on the next pass.
    fixture.settings("version = 1\n\n[tasks]\nmax_running = 1\n");
    let first = worker.tick().expect("the pass ran");
    assert_eq!(first.steps.len(), 1, "{first:?}");
    assert_eq!(first.steps[0].task, "A");

    // Two slots apply on the next pass with no restart.
    fixture.settings("version = 1\n\n[tasks]\nmax_running = 2\n");
    let second = worker.tick().expect("the second pass ran");
    assert_eq!(second.steps.len(), 2, "{second:?}");
}

#[test]
fn the_tick_interval_is_read_from_the_settings_on_every_pass() {
    // Bug 4 of the M10 gate: `settings set tasks.tick_secs 10` was written and
    // shown, and the running service kept its 15 s. The settings are re-read per
    // pass and the pass answers the interval it read, so the loop sleeps the new
    // one with no restart.
    let fixture = Fixture::new(vec![started(), added(2, "A")]);
    let forge: SharedForge = Arc::new(NoForge);
    let worker = Fixture::worker(
        &fixture,
        Arc::new(Scripted::default()),
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    let started_with = Duration::from_secs(20);

    // Nothing names the key: the pass answers none, so the loop keeps the
    // interval it was started with.
    let unset = worker.tick().expect("the pass ran");
    assert_eq!(unset.interval_secs, None, "nobody set it: {unset:?}");
    assert_eq!(unset.next_interval(started_with), started_with);

    // The person's setting is picked up by the same worker's next pass.
    fixture.settings("version = 1\n\n[tasks]\ntick_secs = 10\n");
    let ten = worker.tick().expect("the second pass ran");
    assert_eq!(
        ten.interval_secs,
        Some(10),
        "the setting is read per pass: {ten:?}"
    );
    assert_eq!(ten.next_interval(started_with), Duration::from_secs(10));

    // And a second change is picked up the same way.
    fixture.settings("version = 1\n\n[tasks]\ntick_secs = 3\n");
    let three = worker.tick().expect("the third pass ran");
    assert_eq!(three.next_interval(started_with), Duration::from_secs(3));

    // The older `[tick] interval_secs` spelling reaches the same key through
    // the settings' legacy layer, read from the person's pre-M9 `config.toml`
    // rather than `settings.toml`, so a run that never migrated still moves.
    std::fs::remove_file(
        fixture
            .home
            .join(".config")
            .join("shprd")
            .join("settings.toml"),
    )
    .expect("the settings file goes");
    std::fs::write(
        fixture
            .home
            .join(".config")
            .join("shprd")
            .join("config.toml"),
        "[tick]\ninterval_secs = 7\n",
    )
    .expect("write the old config");
    let seven = worker.tick().expect("the fourth pass ran");
    assert_eq!(
        seven.next_interval(started_with),
        Duration::from_secs(7),
        "the old config key is read too"
    );
}

/// A facts source that lets another decider win the race for the verdict.
///
/// `live` is asked once per pass, after the log was folded and before the plan
/// is made — exactly the window a `shprd watch` runs in. This one records the
/// review's verdict itself, so the pass plans a verdict step from a state that
/// is already stale.
struct Racing {
    /// The repository whose log the competing verdict is appended to.
    repo: PathBuf,
    /// Every call `live` made, so a test can assert the race really happened.
    raced: Arc<Mutex<usize>>,
}

impl FactsSource for Racing {
    fn pr(&self, _task: &shprd_core::state::Task, _state: &RunState) -> Option<PrFacts> {
        None
    }

    fn live(&self, state: &RunState) -> BTreeSet<String> {
        let task = state.tasks.get("A").expect("the fixture's task");
        let request = task
            .attempts
            .last()
            .and_then(|attempt| attempt.reviews.last())
            .expect("the fixture requested a review");
        let path = self.repo.join(".shprd").join("events.jsonl");
        let mut log = EventLog::open(&path).expect("open the log");
        log.append(
            Actor::Engine,
            EventKind::GatePassed {
                task: String::from("A"),
                attempt: 1,
                gate: String::from("review"),
                findings: Vec::new(),
                source: Some(ReviewSource {
                    reviewer: request.reviewer.clone(),
                    findings_sha256: shprd_core::hash::sha256_hex(b"[]"),
                    request_seq: request.seq,
                }),
            },
            &SystemClock,
        )
        .expect("the competing verdict is recorded");
        *self.raced.lock().expect("the race counter") += 1;
        BTreeSet::new()
    }
}

#[test]
fn a_verdict_another_decider_already_recorded_is_not_recorded_twice() {
    // Bug found by the M9 gate's reviewer: a `shprd watch` racing the service
    // could fold one reviewer's packet into two gate results, because both plan
    // from a state that says the review is owed and a second `gate_passed`
    // answering the same request used to be accepted. The log refuses it now,
    // and the pass that loses says the review is already decided.
    let fixture = handed_in_and_reviewed();
    write_findings(&fixture, "A", "[]");
    let raced = Arc::new(Mutex::new(0));
    let facts: Arc<dyn FactsSource> = Arc::new(Racing {
        repo: fixture.repo.clone(),
        raced: Arc::clone(&raced),
    });
    let mut worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );
    worker.facts = facts;

    let report = worker.tick().expect("the pass ran");

    assert_eq!(*raced.lock().expect("the race counter"), 1, "the race ran");
    assert_eq!(report.steps.len(), 1, "{:?}", report.steps);
    assert_eq!(report.steps[0].action, "verdict");
    assert!(
        report.steps[0].ok,
        "losing the race is not a failure: {:?}",
        report.steps
    );
    assert!(
        report.steps[0].detail.contains("already decided"),
        "{:?}",
        report.steps
    );
    let verdicts = fixture
        .events()
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                EventKind::GatePassed { task, gate, .. } | EventKind::GateFailed { task, gate, .. }
                    if task == "A" && gate == "review"
            )
        })
        .count();
    assert_eq!(verdicts, 1, "one review, one verdict");
}

/// A task worktree an older build made has no `info/exclude` entries, so the
/// worker's brief would claim a protection that is not there. The pass repairs
/// every live worktree it finds, before it plans anything.
#[test]
fn a_pass_excludes_shprds_state_in_a_worktree_made_before_the_change() {
    use shprd_core::event::ResourceKind;

    // A real repository, because the repair drives git.
    let temp = TempDir::new().expect("temp dir");
    let repo = temp.path().join("repo");
    let home = temp.path().join("home");
    std::fs::create_dir_all(&repo).expect("mkdir the repo");
    std::fs::create_dir_all(&home).expect("mkdir the home");
    let git = |args: &[&str], dir: &Path| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(&["init", "-q", "-b", "main"], &repo);
    git(&["config", "user.name", "shprd tests"], &repo);
    git(&["config", "user.email", "tests@example.invalid"], &repo);
    std::fs::write(repo.join("a.txt"), "one\n").expect("a seed file");
    git(&["add", "."], &repo);
    git(&["commit", "-q", "-m", "seed"], &repo);

    // A worktree as git makes one, with no exclusions: what an older shprd left.
    let worktree = home.join(".shprd/wt/repo/r1/T1");
    std::fs::create_dir_all(worktree.parent().expect("a parent")).expect("mkdir the wt root");
    let text = worktree.display().to_string();
    git(
        &["worktree", "add", "-q", "-b", "shprd/r1/T1", &text, "main"],
        &repo,
    );
    let exclude = repo.join(".git/info/exclude");
    std::fs::write(&exclude, "").expect("an empty exclude file");

    // The log names the worktree as live, the way a spawn records one.
    let events = vec![
        started(),
        added(2, "T1"),
        ev(
            3,
            EventKind::Resource {
                action: shprd_core::event::ResourceAction::Created,
                kind: ResourceKind::Worktree,
                name: text.clone(),
                task: Some(String::from("T1")),
            },
        ),
    ];
    let fixture = Fixture {
        _temp: temp,
        repo: repo.clone(),
        home: home.clone(),
    };
    let mut log = EventLog::open(&fixture.repo.join(".shprd/events.jsonl")).expect("open the log");
    let clock = SystemClock;
    for event in events {
        log.append(event.actor, event.kind, &clock)
            .expect("append the fixture");
    }
    let forge: SharedForge = Arc::new(NoForge);
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        forge,
        Config::default(),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.tick().expect("the pass ran");

    let text = std::fs::read_to_string(&exclude).expect("the exclude file");
    for pattern in ["/.shprd/", "/.dagr/"] {
        assert!(
            text.lines().any(|line| line.trim() == pattern),
            "{pattern} was not repaired into:\n{text}"
        );
    }
    assert!(
        shprd_git::git::Git::new(&worktree)
            .is_clean()
            .expect("git status"),
        "the repaired worktree still reports shprd's state"
    );
}

/// A task that handed in and whose reviewer was asked, with no verdict since.
fn reviewer_out() -> Fixture {
    let mut log = vec![started(), added(2, "A")];
    log.extend(handed_in(3));
    log.push(ev(
        5,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 1,
            reviewer: String::from("opencode"),
            degraded: false,
            note: None,
            head: None,
        },
    ));
    Fixture::new(log)
}

#[test]
fn a_review_out_too_long_becomes_one_card_with_a_review_again_choice() {
    let fixture = reviewer_out();
    let worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );
    let now = SystemClock.now_ms();

    // Not yet: the reviewer was asked a moment ago.
    worker.watch_reviews(now);
    assert!(fixture.state().asks.is_empty());

    // Half an hour on, with no verdict, a person is asked — once.
    let later = now + shprd_core::review::STUCK_AFTER_MS + 1;
    worker.watch_reviews(later);
    worker.watch_reviews(later);
    let state = fixture.state();
    assert_eq!(state.asks.len(), 1, "{:?}", state.asks);
    let ask = state.asks.values().next().expect("the card");
    assert_eq!(ask.id, shprd_core::review::stuck_ask(1, 1));
    assert!(ask.text.contains("opencode"), "{}", ask.text);
    assert!(
        ask.options
            .iter()
            .any(|choice| choice == shprd_core::review::REVIEW_AGAIN_CHOICE),
        "{:?}",
        ask.options
    );
    let snapshot = shprd_server::snapshot::snapshot(&state, later);
    assert_eq!(snapshot.asks.len(), 1, "the board shows the card");

    // `review again` records a new request; a second silence is a new card.
    append(
        &fixture,
        Actor::Engine,
        EventKind::AskAnswered {
            task: String::from("A"),
            ask: shprd_core::review::stuck_ask(1, 1),
            answer: String::from(shprd_core::review::REVIEW_AGAIN_CHOICE),
        },
    );
    append(
        &fixture,
        Actor::Engine,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 1,
            reviewer: String::from("opencode"),
            degraded: false,
            note: None,
            head: None,
        },
    );
    worker.watch_reviews(later + shprd_core::review::STUCK_AFTER_MS + 1);
    assert_eq!(fixture.state().asks.len(), 2);
}

#[test]
fn a_stuck_review_is_a_card_only_when_the_reviewer_is_dead() {
    use shprd_server::StuckVerdict;
    for (verdict, cards) in [
        (StuckVerdict::Alive, 0),
        (StuckVerdict::Restarted, 0),
        (StuckVerdict::Dead, 1),
    ] {
        let fixture = reviewer_out();
        let mut worker = reviewing(
            &fixture,
            Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
        );
        worker.probe_stuck = Some(Arc::new(
            move |_repo: &Path, task: &str, attempt, reviewer: &str| {
                assert_eq!((task, attempt, reviewer), ("A", 1, "opencode"));
                verdict
            },
        ));
        let later = SystemClock.now_ms() + shprd_core::review::STUCK_AFTER_MS + 1;
        worker.watch_reviews(later);
        assert_eq!(fixture.state().asks.len(), cards, "{verdict:?}");
    }
}

#[test]
fn a_verdict_after_the_stuck_card_is_recorded_and_closes_the_card() {
    let fixture = reviewer_out();
    let worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );
    let later = SystemClock.now_ms() + shprd_core::review::STUCK_AFTER_MS + 1;
    worker.watch_reviews(later);
    let state = fixture.state();
    assert!(shprd_core::review::stuck_card_open(&state, "A"));
    // The reviewer finishes after the card: the gate is recorded.
    let request = state.tasks["A"].latest_attempt().unwrap().reviews[0].clone();
    append(
        &fixture,
        Actor::Engine,
        EventKind::GatePassed {
            task: String::from("A"),
            attempt: 1,
            gate: String::from("review"),
            findings: Vec::new(),
            source: Some(ReviewSource {
                reviewer: request.reviewer.clone(),
                findings_sha256: shprd_core::hash::sha256_hex(b"[]"),
                request_seq: request.seq,
            }),
        },
    );
    let state = fixture.state();
    assert!(!shprd_core::review::stuck_card_open(&state, "A"));
    let ask = state.asks.values().next().expect("the card");
    assert_eq!(
        ask.answer.as_ref().map(|a| a.text.as_str()),
        Some("reviewed")
    );
}

#[test]
fn a_review_with_no_reviewer_left_is_one_plain_card_asked_again_once_answered() {
    let fixture = reviewer_out();
    let mut worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );
    worker.switch_reviewers = Some(Arc::new(|_repo: &Path| {
        vec![shprd_core::review::ReviewSwitch::NoneLeft {
            task: String::from("A"),
            attempt: 1,
            why: String::from("codex is out of quota until Dec 18"),
        }]
    }));
    let now = SystemClock.now_ms();

    // At once, not after half an hour, and only once while it waits.
    worker.watch_reviews(now);
    worker.watch_reviews(now);
    let state = fixture.state();
    assert_eq!(state.asks.len(), 1, "{:?}", state.asks);
    let ask = state.asks.values().next().expect("the card");
    assert_eq!(ask.id, shprd_core::review::stuck_ask(1, 1));
    assert!(ask.text.contains("no reviewer can review"), "{}", ask.text);
    assert!(
        ask.text.contains("codex is out of quota until Dec 18"),
        "{}",
        ask.text
    );
    assert!(!ask.text.contains("shprd "), "no commands: {}", ask.text);

    // Answered, and the retry was refused again: the person is asked again.
    append(
        &fixture,
        Actor::Engine,
        EventKind::AskAnswered {
            task: String::from("A"),
            ask: shprd_core::review::stuck_ask(1, 1),
            answer: String::from(shprd_core::review::REVIEW_AGAIN_CHOICE),
        },
    );
    worker.watch_reviews(now);
    assert_eq!(fixture.state().asks.len(), 2);
}

#[test]
fn a_reviewer_that_ended_without_a_verdict_is_a_card_at_once_and_not_a_loop() {
    let fixture = reviewer_out();
    let mut worker = reviewing(
        &fixture,
        Arc::new(|_repo: &Path, task: &str| Ok(format!("started a reviewer on {task}"))),
    );
    worker.switch_reviewers = Some(Arc::new(|_repo: &Path| {
        vec![shprd_core::review::ReviewSwitch::Ended {
            task: String::from("A"),
            attempt: 1,
            reviewer: String::from("pi"),
            cut_off: false,
        }]
    }));
    let now = SystemClock.now_ms();

    // At once, not after half an hour, and only once while it waits.
    worker.watch_reviews(now);
    worker.watch_reviews(now);
    let state = fixture.state();
    assert_eq!(state.asks.len(), 1, "{:?}", state.asks);
    let ask = state.asks.values().next().expect("the card");
    assert!(
        ask.text.contains("the reviewer finished without a verdict"),
        "{}",
        ask.text
    );
    assert!(!ask.text.contains("hung"), "{}", ask.text);
    assert!(
        ask.options
            .iter()
            .any(|choice| choice == shprd_core::review::REVIEW_AGAIN_CHOICE)
    );

    // `review again`, and the same reviewer ends the same way: the second card
    // no longer offers the loop.
    append(
        &fixture,
        Actor::Engine,
        EventKind::AskAnswered {
            task: String::from("A"),
            ask: shprd_core::review::stuck_ask(1, 1),
            answer: String::from(shprd_core::review::REVIEW_AGAIN_CHOICE),
        },
    );
    append(
        &fixture,
        Actor::Engine,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 1,
            reviewer: String::from("pi"),
            degraded: false,
            note: None,
            head: None,
        },
    );
    worker.watch_reviews(now);
    let state = fixture.state();
    assert_eq!(state.asks.len(), 2, "{:?}", state.asks);
    let second = state
        .asks
        .values()
        .find(|ask| ask.id == shprd_core::review::stuck_ask(1, 2))
        .expect("the second card");
    assert_eq!(
        second.options,
        vec![shprd_core::review::STUCK_DROP_CHOICE.to_string()]
    );
}

/// A task added with an explicit scope.
fn added_scoped(seq: u64, id: &str, scope: &str) -> Event {
    ev(
        seq,
        EventKind::TaskAdded {
            task: id.to_string(),
            title: format!("task {id}"),
            scope: vec![scope.to_string()],
            acceptance: vec![String::from("it works")],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        },
    )
}

/// `id` spawned at attempt 1, so it is Working.
fn spawned_ev(seq: u64, id: &str) -> Event {
    ev(
        seq,
        EventKind::Spawned {
            task: id.to_string(),
            attempt: 1,
            agent: String::from("claude"),
            model: None,
            worktree: format!("/wt/{id}"),
            branch: format!("shprd/r1/{id}"),
        },
    )
}

#[test]
fn a_task_sharing_a_running_tasks_paths_starts_and_its_old_wait_line_clears() {
    // Declared paths are a hint, not a lock: T4 names the file the running T1
    // names, and starts. The "in use by" line an older build left on its card
    // is cleared on the pass.
    let fixture = Fixture::new(vec![
        started(),
        added_scoped(2, "T1", "calc/ops.py"),
        spawned_ev(3, "T1"),
        added_scoped(4, "T4", "calc/ops.py"),
        added_scoped(5, "T5", "calc"),
        ev(
            6,
            EventKind::TaskStatus {
                task: "T5".to_string(),
                message: "Waiting: calc is in use by T1".to_string(),
                progress: None,
            },
        ),
    ]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut cfg = config(shprd_core::config::MergePolicy::Auto);
    // One slot (T1 has no live agent here, so it holds none): T4 takes it, and
    // T5 stays queued at the cap.
    cfg.tick.max_running = 1;
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        cfg,
        recording_start(Arc::clone(&calls)),
    );
    let report = worker.tick().expect("the pass ran");
    assert!(report.ok(), "{:?}", report.steps);
    assert_eq!(*calls.lock().expect("calls"), vec![String::from("T4")]);
    let state = fixture.state();
    assert!(state.escalations.is_empty(), "{:?}", state.escalations);
    let status = state.tasks["T5"]
        .last_status
        .as_ref()
        .expect("a status line");
    assert_eq!(status.message, "No longer waiting");
}

#[test]
fn overlapping_tasks_all_start_in_one_pass() {
    let fixture = Fixture::new(vec![
        started(),
        added_scoped(2, "T1", "calc/ops.py"),
        spawned_ev(3, "T1"),
        added_scoped(4, "T4", "calc/ops.py"),
        added_scoped(5, "T5", "README.md"),
        added_scoped(6, "T6", "docs"),
        added_scoped(7, "T7", "README.md"),
    ]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut cfg = config(shprd_core::config::MergePolicy::Auto);
    cfg.tick.max_running = 5;
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        cfg,
        recording_start(Arc::clone(&calls)),
    );
    let report = worker.tick().expect("the pass ran");
    assert!(report.ok(), "{:?}", report.steps);
    assert_eq!(
        *calls.lock().expect("calls"),
        vec![
            String::from("T4"),
            String::from("T5"),
            String::from("T6"),
            String::from("T7")
        ]
    );
}

/// A repository, an `origin` it pushes to, and two task branches in their own
/// worktrees, as a forge landing sees them: `shprd/r1/A` modifies `proof.log`,
/// which `main` has since deleted (a modify/delete clash), and `shprd/r1/B`
/// adds a file of its own and merges cleanly.
///
/// Returns the worktrees and heads of A and B.
fn clashing_and_clean(fixture: &Fixture) -> [(PathBuf, String); 2] {
    let origin = fixture.home.join("origin.git");
    std::fs::create_dir_all(&origin).expect("mkdir origin");
    git_in(&origin, &["init", "--bare", "-b", "main"]);
    git_in(&fixture.repo, &["init", "-b", "main"]);
    std::fs::write(fixture.repo.join("proof.log"), "numbers\n").expect("write proof");
    git_in(&fixture.repo, &["add", "proof.log"]);
    git_in(&fixture.repo, &["commit", "-m", "seed"]);
    git_in(
        &fixture.repo,
        &["remote", "add", "origin", &origin.display().to_string()],
    );
    git_in(&fixture.repo, &["push", "origin", "main"]);
    let mut out = Vec::new();
    for (id, file, text) in [("A", "proof.log", "changed\n"), ("B", "b.txt", "b\n")] {
        let tree = fixture.home.join(format!("wt-{id}"));
        git_in(
            &fixture.repo,
            &[
                "worktree",
                "add",
                "-b",
                &format!("shprd/r1/{id}"),
                &tree.display().to_string(),
                "main",
            ],
        );
        std::fs::write(tree.join(file), text).expect("write the work");
        git_in(&tree, &["add", file]);
        git_in(&tree, &["commit", "-m", &format!("work of {id}")]);
        let head = git_in(&tree, &["rev-parse", "HEAD"]);
        out.push((tree, head));
    }
    // Work that landed after both were cut: `proof.log` is gone.
    git_in(&fixture.repo, &["rm", "proof.log"]);
    git_in(&fixture.repo, &["commit", "-m", "drop proof.log"]);
    git_in(&fixture.repo, &["push", "origin", "main"]);
    let b = out.pop().expect("b");
    let a = out.pop().expect("a");
    [a, b]
}

#[test]
fn a_hand_in_that_clashes_goes_back_before_its_review_and_spends_no_round() {
    // clash-early: A's branch edits proof.log, which the integration branch has
    // since deleted. The pass finds that before it starts a reviewer: A gets
    // the landing's failed integrate gate, no reviewer runs, and the next pass
    // redoes it without counting a review round.
    let fixture = Fixture::plain(vec![started()]);
    let [(tree_a, _), _] = clashing_and_clean(&fixture);
    git_in(&fixture.repo, &["branch", "integration/m8", "main"]);
    for event in [
        added(2, "A"),
        ev(
            3,
            EventKind::Spawned {
                task: String::from("A"),
                attempt: 1,
                agent: String::from("claude"),
                model: None,
                worktree: tree_a.display().to_string(),
                branch: String::from("shprd/r1/A"),
            },
        ),
        ev(
            4,
            EventKind::Reported {
                task: String::from("A"),
                attempt: 1,
                status: ReportStatus::Completed,
                summary: String::from("done"),
                tests: Vec::new(),
                checks: vec![CheckReport {
                    gate: String::from("tests"),
                    command: String::from("cargo test"),
                    exit_code: Some(0),
                    output_tail: String::new(),
                    pre_existing: None,
                }],
                changed_paths: Vec::new(),
                commit: None,
                skills_used: Vec::new(),
                proofs: Vec::new(),
            },
        ),
    ] {
        append(&fixture, event.actor, event.kind);
    }
    fixture
        .settings("version = 1\n\n[roles.reviewer]\nagent = \"codex\"\nmodel = \"gpt-5-codex\"\n");
    let reviewed = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&reviewed);
    let review: shprd_server::Reviewer = Arc::new(move |_repo: &Path, task: &str| {
        recorded
            .lock()
            .map_err(|_| String::from("the call log is poisoned"))?
            .push(task.to_string());
        Ok(format!("started a reviewer on {task}"))
    });
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Ask),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.review = Some(review);
    let report = worker.tick().expect("the pass ran");
    assert!(report.ok(), "{:?}", report.steps);
    assert!(
        reviewed.lock().expect("calls").is_empty(),
        "no reviewer is started on work that cannot land"
    );
    let state = fixture.state();
    let task = &state.tasks["A"];
    assert!(
        shprd_core::rules::landing_conflict(task),
        "{:?}",
        task.attempts
    );
    assert!(
        task.attempts[0].reviews.is_empty(),
        "no review round was requested"
    );
    let finding = &task.attempts[0].gates.last().expect("the gate").findings[0];
    assert!(
        finding.detail.contains("latest integration/m8"),
        "the redo is told which tip to bring its work onto: {}",
        finding.detail
    );
    // And the very next pass starts the new attempt, with no one pressing Retry.
    let next = worker.tick().expect("the next pass ran");
    assert!(
        next.steps
            .iter()
            .any(|step| step.action == "send_back" && step.task == "A" && step.ok),
        "A is redone by the next pass: {next:?}"
    );
}

/// A forge that holds one open pull request per task, each at its branch tip.
fn forge_with(tasks: &[(&str, u64, &str)]) -> Arc<SharedFake> {
    Arc::new(SharedFake::new(
        tasks
            .iter()
            .map(|(id, number, head)| {
                (
                    Pr {
                        number: *number,
                        url: format!("https://example.invalid/pull/{number}"),
                        head: format!("shprd/r1/{id}"),
                    },
                    PrStatus {
                        approved: false,
                        checks_passed: Some(true),
                        merged: false,
                        head_sha: (*head).to_string(),
                        checks_detail: Default::default(),
                    },
                )
            })
            .collect(),
    ))
}

#[test]
fn a_clash_found_while_landing_sends_the_task_back_and_never_blocks_the_next_task() {
    // The live case: a modify/delete clash, the branch checked out in its
    // worktree, a forge landing. The clash is recorded as the failed landing
    // gate the planner sends back on (with the file named), the stale pull
    // request is closed, and an approved task that merges cleanly lands in the
    // very same pass: one task's failed landing never starves another's.
    let fixture = Fixture::plain(vec![started()]);
    let [(tree_a, head_a), (tree_b, head_b)] = clashing_and_clean(&fixture);
    // A forge landing is a repository with a remote: the fixture has `origin`.
    assert!(
        git_in(&fixture.repo, &["remote", "get-url", "origin"]).ends_with("origin.git"),
        "the fixture repository has a remote"
    );
    // The integration branch the protected-path check diffs against.
    git_in(&fixture.repo, &["branch", "integration/m8", "main"]);
    let mut log = Vec::new();
    log.extend(ready_task(
        2,
        "A",
        &head_a,
        &tree_a.display().to_string(),
        "shprd/r1/A",
        1,
    ));
    // Sequence numbers must match the log's own: a review's request is named by
    // its position, and A's six events fill 2..=7.
    log.extend(ready_task(
        8,
        "B",
        &head_b,
        &tree_b.display().to_string(),
        "shprd/r1/B",
        2,
    ));
    for event in log {
        append(&fixture, event.actor, event.kind);
    }
    let forge = forge_with(&[("A", 1, &head_a), ("B", 2, &head_b)]);
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        forge.clone(),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    let report = worker.tick().expect("the pass ran");
    // The clash is found as the pass starts, when A's branch is brought onto
    // the base, so no landing of A is even planned; the task is on its way back.
    assert!(
        !report
            .steps
            .iter()
            .any(|step| step.action == "land" && step.task == "A"),
        "A is not landed: {report:?}"
    );
    // B merges cleanly, so it is brought onto the base and is not held up by
    // A's clash. The scripted forge still shows B's pull request at the head it
    // had before the merge, so this pass cannot finish the landing; a real
    // forge follows the push.
    let state = fixture.state();
    let b = state.tasks.get("B").expect("B");
    assert!(!shprd_core::rules::landing_conflict(b), "{:?}", b.attempts);
    assert!(
        std::process::Command::new("git")
            .args(["merge-base", "--is-ancestor", "main", "shprd/r1/B"])
            .current_dir(&fixture.repo)
            .status()
            .expect("git runs")
            .success(),
        "B was brought onto the base"
    );
    let calls = forge.calls();
    assert!(
        calls.iter().any(|call| call.starts_with("close 1 ")),
        "the stale pull request is closed: {calls:?}"
    );
    assert!(
        calls.iter().all(|call| !call.starts_with("merge 1 ")),
        "the clashing task is never merged: {calls:?}"
    );
    let state = fixture.state();
    let a = state.tasks.get("A").expect("A");
    assert!(
        shprd_core::rules::landing_conflict(a),
        "the clash is recorded for the planner to send back on: {:?}",
        a.attempts
    );
    // And the next pass sends it back for a fresh attempt.
    let next = worker.tick().expect("the next pass ran");
    assert!(
        next.steps
            .iter()
            .any(|step| step.action == "send_back" && step.task == "A"),
        "A is sent back: {next:?}"
    );
}

/// A fixture where A has passed review and its landing clashes with work that
/// landed after it, run through the pass that finds the clash and plans the
/// send-back, with `fixer` as the way to reach the worker's session.
fn landing_clash_pass(
    fixer: Option<shprd_server::ClashFixer>,
) -> (
    Fixture,
    Arc<Mutex<Vec<String>>>,
    Worker,
    shprd_server::TickReport,
) {
    let fixture = Fixture::plain(vec![started()]);
    let [(tree_a, head_a), (tree_b, head_b)] = clashing_and_clean(&fixture);
    git_in(&fixture.repo, &["branch", "integration/m8", "main"]);
    let mut log = Vec::new();
    log.extend(ready_task(
        2,
        "A",
        &head_a,
        &tree_a.display().to_string(),
        "shprd/r1/A",
        1,
    ));
    log.extend(ready_task(
        8,
        "B",
        &head_b,
        &tree_b.display().to_string(),
        "shprd/r1/B",
        2,
    ));
    for event in log {
        append(&fixture, event.actor, event.kind);
    }
    let forge = forge_with(&[("A", 1, &head_a), ("B", 2, &head_b)]);
    let starts = Arc::new(Mutex::new(Vec::new()));
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::clone(&starts)),
    );
    worker.fix_clash = fixer;
    let report = worker.tick().expect("the pass that finds the clash ran");
    (fixture, starts, worker, report)
}

#[test]
fn a_clash_goes_back_to_the_workers_open_session_and_spends_no_new_attempt() {
    let sent: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&sent);
    let (fixture, starts, worker, next) = landing_clash_pass(Some(Arc::new(
        move |_repo: &Path, task: &str, message: &str| {
            record
                .lock()
                .map_err(|_| String::from("poisoned"))?
                .push((task.to_string(), message.to_string()));
            Ok(String::from("typed into its open session"))
        },
    )));
    let step = next
        .steps
        .iter()
        .find(|step| step.action == "send_back" && step.task == "A")
        .unwrap_or_else(|| panic!("A is handed back: {next:?}"));
    assert!(
        step.detail.contains("sent to its own worker") && step.detail.contains("no new attempt"),
        "the pass says which path it took: {}",
        step.detail
    );
    assert!(
        starts.lock().expect("lock").is_empty(),
        "no fresh attempt is started"
    );
    let sent = sent.lock().expect("lock");
    assert_eq!(sent.len(), 1, "the worker is told once: {sent:?}");
    assert_eq!(sent[0].0, "A");
    assert!(
        sent[0].1.contains("proof.log") && sent[0].1.contains("Files in conflict"),
        "the message names the files in conflict: {}",
        sent[0].1
    );
    assert!(
        sent[0].1.contains("Commits that landed in between") && sent[0].1.contains("main"),
        "and the commits that landed meanwhile: {}",
        sent[0].1
    );
    let state = fixture.state();
    let a = state.tasks.get("A").expect("A");
    assert_eq!(a.status, shprd_core::state::TaskStatus::Working);
    assert_eq!(a.attempts.len(), 1, "the same attempt carries on");
    let fix = a.attempts[0]
        .clash_fix
        .as_ref()
        .expect("the hand-back is recorded");
    assert!(fix.awaiting);
    assert!(
        fixture.events().iter().any(|event| matches!(
            &event.kind,
            EventKind::ClashFixSent { how, files, .. }
                if how == "typed into its open session" && files.iter().any(|f| f == "proof.log")
        )),
        "the log says how the worker was reached"
    );
    // The pass after that leaves the worker to its work.
    let after = worker.tick().expect("a further pass ran");
    assert!(
        !after.steps.iter().any(|step| step.action == "send_back"),
        "nothing more is sent: {after:?}"
    );
}

#[test]
fn a_clash_with_no_reachable_session_falls_back_to_a_fresh_attempt_and_says_so() {
    let (fixture, starts, _worker, next) =
        landing_clash_pass(Some(Arc::new(|_: &Path, _: &str, _: &str| {
            Err(String::from(
                "its session has ended; claude left no session to resume",
            ))
        })));
    let step = next
        .steps
        .iter()
        .find(|step| step.action == "send_back" && step.task == "A")
        .unwrap_or_else(|| panic!("A is sent back: {next:?}"));
    assert!(
        step.detail.contains("no session to fix the clash in")
            && step.detail.contains("starting a fresh attempt"),
        "the pass says the fallback was taken: {}",
        step.detail
    );
    assert_eq!(
        *starts.lock().expect("lock"),
        vec![String::from("A")],
        "a fresh attempt is started"
    );
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(event.kind, EventKind::ClashFixSent { .. })),
        "nothing is recorded as handed back"
    );
    assert!(
        fixture.events().iter().any(|event| matches!(
            &event.kind,
            EventKind::ClashFixUnreached { reason, .. } if reason.contains("session has ended")
        )),
        "the log says the fallback path was taken, and why"
    );
}

#[test]
fn a_clash_with_no_session_wired_goes_back_for_a_fresh_attempt_as_before() {
    let (_fixture, starts, worker, _report) = landing_clash_pass(None);
    assert!(worker.fix_clash.is_none());
    assert_eq!(*starts.lock().expect("lock"), vec![String::from("A")]);
}

/// How the task's own work reached the base before the pass looked.
#[derive(Clone, Copy)]
enum OwnMerge {
    /// A merge commit made on the base (the engine's, or one on the forge).
    Commit,
    /// A squash merge: the change is on the base as one other commit.
    Squash,
    /// Only the forge says so: its pull request merged, the base is not read.
    ForgeOnly,
}

/// A passed task whose pull request merged, in `how`, before this pass: the
/// base holds (or the forge reports) its own merge. The pass records it as
/// landed with the pull request's number, and never as a clash with work that
/// landed after it, nor redoes it.
fn own_merge_is_a_landing(how: OwnMerge) {
    let fixture = Fixture::plain(vec![started()]);
    let [(tree_a, head_a), _] = clashing_and_clean(&fixture);
    git_in(&fixture.repo, &["branch", "integration/m8", "main"]);
    // The base has moved on (`proof.log` is gone), so a branch that is not
    // an ancestor of it would clash with the base on that file.
    match how {
        OwnMerge::Commit => {
            // A's change to the deleted file is resolved by keeping the change.
            let merge = std::process::Command::new("git")
                .args(["merge", "--no-ff", "--no-commit", &head_a])
                .current_dir(&fixture.repo)
                .output()
                .expect("git runs");
            assert!(!merge.status.success(), "the merge stops on the clash");
            git_in(&fixture.repo, &["add", "proof.log"]);
            git_in(&fixture.repo, &["commit", "-m", "Merge A"]);
        }
        OwnMerge::Squash => {
            git_in(&fixture.repo, &["checkout", &head_a, "--", "proof.log"]);
            git_in(&fixture.repo, &["commit", "-m", "SHP-A (#1)"]);
        }
        OwnMerge::ForgeOnly => {}
    }
    git_in(&fixture.repo, &["push", "origin", "main"]);
    git_in(&fixture.repo, &["branch", "-f", "integration/m8", "main"]);
    for event in ready_task(
        2,
        "A",
        &head_a,
        &tree_a.display().to_string(),
        "shprd/r1/A",
        1,
    ) {
        append(&fixture, event.actor, event.kind);
    }
    let forge = Arc::new(SharedFake::new(vec![(
        Pr {
            number: 1,
            url: String::from("https://example.invalid/pull/1"),
            head: String::from("shprd/r1/A"),
        },
        PrStatus {
            approved: false,
            checks_passed: Some(true),
            merged: true,
            head_sha: head_a.clone(),
            checks_detail: Default::default(),
        },
    )]));
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        forge,
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.tick().expect("the pass ran");
    let events = fixture.events();
    let state = fixture.state();
    let task = &state.tasks["A"];
    assert!(
        !shprd_core::rules::landing_conflict(task),
        "no clash is recorded against its own merge: {:?}",
        task.attempts
    );
    assert!(
        events.iter().any(|e| matches!(
            e.kind,
            EventKind::TaskLanded {
                number: Some(1),
                ..
            }
        )),
        "the landing is recorded with the pull request's number"
    );
    assert_eq!(
        task.status,
        shprd_core::state::TaskStatus::Integrated,
        "{:?}",
        task.attempts
    );
}

#[test]
fn a_task_whose_merge_commit_is_on_the_base_lands_and_is_not_a_clash() {
    own_merge_is_a_landing(OwnMerge::Commit);
}

#[test]
fn a_task_squash_merged_into_the_base_lands_and_is_not_a_clash() {
    own_merge_is_a_landing(OwnMerge::Squash);
}

#[test]
fn a_task_whose_pull_request_the_forge_merged_lands_and_is_not_a_clash() {
    own_merge_is_a_landing(OwnMerge::ForgeOnly);
}

#[test]
fn a_start_the_cap_held_back_waits_queued_and_starts_on_a_later_pass() {
    // T1 works and the cap is one. T2's agent was stopped and a person retried
    // it: the retry was answered "queued" and put in the start queue. Passes
    // under the full cap leave it waiting; the first pass with a free slot
    // starts it, and the queue is empty after.
    let fixture = Fixture::new(vec![
        started(),
        added(2, "T1"),
        spawned_ev(3, "T1"),
        added(4, "T2"),
        spawned_ev(5, "T2"),
        ev(
            6,
            EventKind::TaskStopped {
                task: String::from("T2"),
                attempt: 1,
            },
        ),
    ]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let worker = |cap: u32| {
        let mut cfg = config(shprd_core::config::MergePolicy::Ask);
        cfg.tick.max_running = cap;
        fixture.worker(
            Arc::new(Scripted::default()),
            Arc::new(NoForge),
            cfg,
            recording_start(Arc::clone(&calls)),
        )
    };
    let state_dir = shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None));
    shprd_server::start_queue::enqueue(&state_dir, "T2").expect("the wait is saved");

    let full = worker(1).tick().expect("the pass ran");
    assert!(full.ok(), "{:?}", full.steps);
    assert!(calls.lock().expect("calls").is_empty(), "no slot, no start");
    assert_eq!(shprd_server::start_queue::waiting(&state_dir), ["T2"]);

    let free = worker(2).tick().expect("the next pass ran");
    assert!(free.ok(), "{:?}", free.steps);
    assert_eq!(*calls.lock().expect("calls"), ["T2"]);
    assert!(
        free.steps
            .iter()
            .any(|step| step.action == "start" && step.task == "T2" && step.ok),
        "{free:?}"
    );
    assert!(shprd_server::start_queue::waiting(&state_dir).is_empty());
}

#[test]
fn a_host_that_cannot_be_asked_holds_a_queued_start_and_starts_it_once_it_answers() {
    // MS7: a queued start is not tried (and dropped) on an unreadable host: it
    // is recorded as skipped, stays queued, and starts on the first pass the
    // host answers.
    let fixture = Fixture::new(vec![
        started(),
        added(2, "T2"),
        spawned_ev(3, "T2"),
        ev(
            4,
            EventKind::TaskStopped {
                task: String::from("T2"),
                attempt: 1,
            },
        ),
    ]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let state_dir = shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None));
    shprd_server::start_queue::enqueue(&state_dir, "T2").expect("the wait is saved");
    let down = fixture.worker(
        Arc::new(UnreadableHost),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Ask),
        recording_start(Arc::clone(&calls)),
    );
    let report = down.tick().expect("the pass ran");
    assert!(
        calls.lock().expect("calls").is_empty(),
        "no start on an unknown host"
    );
    assert!(
        report.steps.iter().any(|step| step.action == "start"
            && step.task == "T2"
            && step.detail.contains("skipped")),
        "{:?}",
        report.steps
    );
    assert_eq!(shprd_server::start_queue::waiting(&state_dir), ["T2"]);

    let up = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Ask),
        recording_start(Arc::clone(&calls)),
    );
    let next = up.tick().expect("the next pass ran");
    assert_eq!(*calls.lock().expect("calls"), ["T2"], "{:?}", next.steps);
    assert!(shprd_server::start_queue::waiting(&state_dir).is_empty());
}

/// A task ready to land at a real tip that has a bare remote to push to, with
/// the fake forge's pull request for it open at `checks`.
fn checks_fixture(
    checks: Option<bool>,
) -> (
    Fixture,
    Arc<SharedFake>,
    Worker,
    (TempDir, String, String),
    TempDir,
) {
    checks_fixture_on(checks, "main")
}

/// [`checks_fixture`] for a run whose base branch is `base` (its integration
/// branch is `integration/m8` either way).
fn checks_fixture_on(
    checks: Option<bool>,
    base: &str,
) -> (
    Fixture,
    Arc<SharedFake>,
    Worker,
    (TempDir, String, String),
    TempDir,
) {
    checks_fixture_with(checks, base, true)
}

/// [`checks_fixture_on`], with the task's pull request open on the forge or not
/// (`open_pr` false: nothing is open yet, so the service has to open it).
fn checks_fixture_with(
    checks: Option<bool>,
    base: &str,
    open_pr: bool,
) -> (
    Fixture,
    Arc<SharedFake>,
    Worker,
    (TempDir, String, String),
    TempDir,
) {
    policy_fixture(
        checks,
        base,
        open_pr,
        shprd_core::config::MergePolicy::Checks,
    )
}

/// [`checks_fixture_with`] under another merge policy.
fn policy_fixture(
    checks: Option<bool>,
    base: &str,
    open_pr: bool,
    policy: shprd_core::config::MergePolicy,
) -> (
    Fixture,
    Arc<SharedFake>,
    Worker,
    (TempDir, String, String),
    TempDir,
) {
    let mut tip = real_tip();
    let remote = TempDir::new().expect("remote dir");
    git_in(remote.path(), &["init", "--bare", "-b", "main"]);
    git_in(
        tip.0.path(),
        &[
            "remote",
            "add",
            "origin",
            &remote.path().display().to_string(),
        ],
    );
    git_in(tip.0.path(), &["push", "origin", "main"]);
    if base != "main" {
        git_in(tip.0.path(), &["branch", base]);
        git_in(tip.0.path(), &["push", "origin", base]);
    }
    // The task's branch carries a commit of its own beyond the base.
    git_in(tip.0.path(), &["checkout", "-b", "shprd/r1/A"]);
    std::fs::write(tip.0.path().join("b.txt"), "b\n").expect("write");
    git_in(tip.0.path(), &["add", "b.txt"]);
    git_in(tip.0.path(), &["commit", "-m", "task work"]);
    tip.2 = git_in(tip.0.path(), &["rev-parse", "HEAD"]);
    let mut log = vec![ev(
        1,
        EventKind::RunStarted {
            run_id: String::from("r1"),
            repo: String::from("/repo"),
            base_branch: base.to_owned(),
            integration_branch: String::from("integration/m8"),
        },
    )];
    log.extend(ready_at(2, &tip));
    if !open_pr {
        // The service has not opened the pull request yet: the log records none.
        log.pop();
    }
    let fixture = Fixture::new(log);
    let forge = Arc::new(SharedFake::new(if open_pr {
        vec![(
            Pr {
                number: 1,
                url: String::from("https://example.invalid/pull/1"),
                head: String::from("shprd/r1/A"),
            },
            PrStatus {
                approved: false,
                checks_passed: checks,
                merged: false,
                head_sha: tip.2.clone(),
                checks_detail: Default::default(),
            },
        )]
    } else {
        Vec::new()
    }));
    forge.with(|f| {
        f.set_failing(
            1,
            vec![(
                String::from("test (ubuntu)"),
                String::from("thread 'x' panicked: boom"),
            )],
        );
    });
    let shared: SharedForge = forge.clone();
    let facts: Arc<dyn FactsSource> = Arc::new(shprd_server::LiveFacts::new(
        Arc::clone(&shared),
        Arc::new(|_state| BTreeSet::new()),
    ));
    let worker = fixture.worker(
        facts,
        shared,
        config(policy),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    (fixture, forge, worker, tip, remote)
}

/// With `tasks.merge = auto` and a run based on its own integration branch (the
/// release target is another branch), a reviewed task lands by itself: no card,
/// no Accept, no escalation. The pass opens and merges the task's pull request
/// into the integration branch.
#[test]
fn auto_merge_lands_a_reviewed_task_on_the_integration_branch_by_itself() {
    let (fixture, forge, worker, tip, _remote) = policy_fixture(
        Some(true),
        "integration/m8",
        true,
        shprd_core::config::MergePolicy::Auto,
    );
    fixture.settings("version = 1\n\n[tasks]\nrelease_target = \"main\"\n");
    let report = worker.tick().expect("the pass ran");
    assert!(
        report.steps.iter().any(|s| s.action == "land" && s.ok),
        "{:?}",
        report.steps
    );
    assert!(
        forge
            .calls()
            .iter()
            .any(|c| c.starts_with("merge 1") && c.contains(&tip.2)),
        "merged at the reviewed head: {:?}",
        forge.calls()
    );
    let state = fixture.state();
    assert_eq!(
        state.tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Integrated)
    );
    assert!(state.escalations.is_empty(), "{:?}", state.escalations);
}

#[test]
fn checks_policy_with_pending_checks_does_not_land() {
    let (fixture, forge, worker, _tip, _remote) = checks_fixture(None);
    let report = worker.tick().expect("the pass ran");
    assert!(report.steps.is_empty(), "{:?}", report.steps);
    assert!(!forge.calls().iter().any(|c| c.starts_with("merge")));
    assert_eq!(
        fixture.state().tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Passed)
    );
}

#[test]
fn checks_policy_with_green_checks_lands() {
    let (fixture, forge, worker, _tip, _remote) = checks_fixture(Some(true));
    let report = worker.tick().expect("the pass ran");
    let land = report.steps.iter().find(|s| s.action == "land");
    assert!(land.is_some_and(|s| s.ok), "{:?}", report.steps);
    assert!(forge.calls().iter().any(|c| c.starts_with("merge 1")));
    assert_eq!(
        fixture.state().tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Integrated)
    );
}

/// A passed task under `checks` with no pull request yet: the service opens the
/// pull request itself, waits while its checks run, and merges it once they are
/// green, with no card for a person and no Accept.
#[test]
fn checks_policy_opens_the_pull_request_and_lands_it_when_checks_pass() {
    for base in ["main", "integration/m8"] {
        let (fixture, forge, worker, tip, _remote) = checks_fixture_with(None, base, false);
        // The fake forge numbers the pull request it will open 1 and reads it at the
        // branch tip with no checks reported yet, as GitHub does for a new one.
        forge.with(|f| {
            f.set_status(
                1,
                PrStatus {
                    approved: false,
                    checks_passed: None,
                    merged: false,
                    head_sha: tip.2.clone(),
                    checks_detail: Default::default(),
                },
            )
        });
        let first = worker.tick().expect("the first pass ran");
        assert!(
            first.steps.iter().any(|s| s.action == "land" && s.ok),
            "{base}: the pass opens the pull request: {:?}",
            first.steps
        );
        assert!(
            forge.calls().iter().any(|c| c.starts_with("create")),
            "{base}: {:?}",
            forge.calls()
        );
        assert!(!forge.calls().iter().any(|c| c.starts_with("merge")));
        // The checks are still running: the next pass waits, quietly.
        let waiting = worker.tick().expect("the waiting pass ran");
        assert!(waiting.steps.is_empty(), "{base}: {:?}", waiting.steps);
        // The checks go green: the next pass merges it.
        forge.with(|f| {
            f.set_status(
                1,
                PrStatus {
                    approved: false,
                    checks_passed: Some(true),
                    merged: false,
                    head_sha: tip.2.clone(),
                    checks_detail: Default::default(),
                },
            )
        });
        let landed = worker.tick().expect("the landing pass ran");
        assert!(
            landed.steps.iter().any(|s| s.action == "land" && s.ok),
            "{base}: {:?}",
            landed.steps
        );
        assert!(
            forge.calls().iter().any(|c| c.starts_with("merge 1")),
            "{base}: {:?}",
            forge.calls()
        );
        let state = fixture.state();
        assert_eq!(
            state.tasks.get("A").map(|task| task.status),
            Some(shprd_core::state::TaskStatus::Integrated),
            "{base}"
        );
        assert!(
            state.escalations.is_empty(),
            "{base}: nobody is asked: {:?}",
            state.escalations
        );
    }
}

/// Red checks on the pull request the service opened send the task back, and
/// nothing merges.
#[test]
fn checks_policy_sends_back_a_task_whose_opened_pull_request_fails_its_checks() {
    let (fixture, forge, worker, tip, _remote) = checks_fixture_with(None, "main", false);
    // The fake forge numbers the pull request it will open 1 and reads it at the
    // branch tip with no checks reported yet, as GitHub does for a new one.
    forge.with(|f| {
        f.set_status(
            1,
            PrStatus {
                approved: false,
                checks_passed: None,
                merged: false,
                head_sha: tip.2.clone(),
                checks_detail: Default::default(),
            },
        )
    });
    worker.tick().expect("the opening pass ran");
    forge.with(|f| {
        f.set_status(
            1,
            PrStatus {
                approved: false,
                checks_passed: Some(false),
                merged: false,
                head_sha: tip.2.clone(),
                checks_detail: Default::default(),
            },
        );
        f.set_failing(
            1,
            vec![(String::from("test (ubuntu)"), String::from("boom"))],
        );
    });
    worker.tick().expect("the failing pass ran");
    assert!(!forge.calls().iter().any(|c| c.starts_with("merge")));
    let state = fixture.state();
    let task = state.tasks.get("A").expect("task A");
    assert!(shprd_core::rules::ci_failed(task), "a failed ci gate");
    assert!(
        !state
            .escalations
            .iter()
            .any(|note| note.body.contains("merge policy asks")),
        "{:?}",
        state.escalations
    );
}

/// `tasks.release_target` names only the release pull request's target: a task
/// lands under the policy of the run's own base, so a green task into an
/// unprotected base lands even when the release goes to `main`.
#[test]
fn a_release_target_of_main_never_holds_a_task_landing_on_the_integration_branch() {
    let (fixture, forge, worker, _tip, _remote) = checks_fixture_on(Some(true), "integration/m8");
    fixture.settings("version = 1\n\n[tasks]\nmerge = \"checks\"\nrelease_target = \"main\"\n");
    let report = worker.tick().expect("the pass ran");
    let land = report.steps.iter().find(|s| s.action == "land");
    assert!(land.is_some_and(|s| s.ok), "{:?}", report.steps);
    assert!(
        forge.calls().iter().any(|c| c.starts_with("merge 1")),
        "{:?} {:?}",
        forge.calls(),
        report.steps
    );
}

#[test]
fn checks_policy_with_a_failed_check_sends_the_task_back_naming_the_check() {
    let (fixture, forge, worker, _tip, _remote) = checks_fixture(Some(false));
    let report = worker.tick().expect("the pass ran");
    let land = report.steps.iter().find(|s| s.action == "land");
    assert!(land.is_some_and(|s| s.ok), "{:?}", report.steps);
    assert!(!forge.calls().iter().any(|c| c.starts_with("merge")));
    let state = fixture.state();
    let task = state.tasks.get("A").expect("task A");
    assert!(
        shprd_core::rules::ci_failed(task),
        "a failed ci gate is recorded"
    );
    let gate = task
        .latest_attempt()
        .and_then(|attempt| attempt.gates.last())
        .expect("a gate");
    assert_eq!(gate.findings.len(), 1);
    assert!(gate.findings[0].title.contains("test (ubuntu)"));
    assert!(gate.findings[0].detail.contains("panicked: boom"));
    assert_eq!(gate.gate, shprd_core::rules::CI_FAILED_GATE);
    assert!(
        gate.findings[0]
            .title
            .contains("https://example.invalid/actions/runs/1"),
        "the finding names the run's link: {}",
        gate.findings[0].title
    );
    // The coordinator is told once, in the ledger.
    let news: Vec<_> = state
        .escalations
        .iter()
        .filter(|note| note.task.as_deref() == Some("A") && note.body.contains("test (ubuntu)"))
        .collect();
    assert_eq!(news.len(), 1, "{:?}", state.escalations);
    // The pull request the pass closed is no longer read as open (audit S38).
    assert!(
        forge.calls().iter().any(|c| c.starts_with("close 1")),
        "{:?}",
        forge.calls()
    );
    assert!(
        fixture.events().iter().any(|event| matches!(
            &event.kind,
            EventKind::TaskPrClosed { task, number: 1 } if task == "A"
        )),
        "the close is on the log"
    );
    assert!(task.pr.is_none(), "{:?}", task.pr);

    // The next pass sends the task back at once: a new attempt is started.
    let calls = Arc::new(Mutex::new(Vec::new()));
    let again = Fixture::worker(
        &fixture,
        Arc::new(Scripted::default()),
        forge,
        config(shprd_core::config::MergePolicy::Checks),
        recording_start(Arc::clone(&calls)),
    );
    let next = again.tick().expect("the second pass ran");
    assert!(
        next.steps.iter().any(|s| s.action == "send_back"),
        "{:?}",
        next.steps
    );
}

/// SHP-35's case through a real pass, as SHP-25 settles it: a task that passed
/// review, declared a protected path (`AGENTS.md`) in its scope and really
/// changed it lands with no Accept; the run's pull request lists the path.
/// Its pull request was closed unmerged earlier.
#[test]
fn a_protected_path_declared_in_scope_lands_with_no_accept() {
    let temp = TempDir::new().expect("temp dir");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir repo");
    git_in(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("AGENTS.md"), "rules\n").expect("write");
    git_in(&repo, &["add", "AGENTS.md"]);
    git_in(&repo, &["commit", "-q", "-m", "base"]);
    git_in(&repo, &["branch", "integration/m8"]);
    git_in(&repo, &["checkout", "-q", "-b", "shprd/r1/A"]);
    std::fs::write(repo.join("AGENTS.md"), "new rules\n").expect("write");
    git_in(&repo, &["commit", "-q", "-am", "work"]);
    let sha = git_in(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    git_in(&repo, &["checkout", "-q", "main"]);
    let worktree = temp.path().join("wt");
    git_in(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            &worktree.display().to_string(),
            "shprd/r1/A",
        ],
    );

    let mut log = vec![started()];
    log.extend(ready_task(
        2,
        "A",
        &sha,
        &worktree.display().to_string(),
        "shprd/r1/A",
        313,
    ));
    // Declared in scope: the task asked for AGENTS.md.
    if let Some(Event {
        kind: EventKind::TaskAdded { scope, .. },
        ..
    }) = log
        .iter_mut()
        .find(|e| matches!(e.kind, EventKind::TaskAdded { .. }))
    {
        scope.push("AGENTS.md".to_string());
    }
    let fixture = Fixture::plain(log);
    // The worker runs in the fixture's own repo: put the git history there.
    let fixture = {
        let target = fixture.repo.clone();
        let status = std::process::Command::new("cp")
            .arg("-R")
            .arg(repo.join(".git"))
            .arg(target.join(".git"))
            .status()
            .expect("cp");
        assert!(status.success());
        git_in(&target, &["checkout", "-q", "-f", "main"]);
        fixture
    };
    // Its earlier pull request is closed unmerged: no pull request for it.
    let mut scripted = Scripted::default();
    scripted.prs.insert("A".to_string(), PrFacts::default());
    let facts: Arc<dyn FactsSource> = Arc::new(scripted);
    let steps = |fixture: &Fixture| {
        let worker = fixture.worker(
            facts.clone(),
            Arc::new(SharedFake::new(vec![])),
            config(shprd_core::config::MergePolicy::Checks),
            recording_start(Arc::new(Mutex::new(Vec::new()))),
        );
        worker
            .tick()
            .expect("the pass ran")
            .steps
            .into_iter()
            .map(|step| step.action)
            .collect::<Vec<_>>()
    };
    let landed = steps(&fixture);
    assert!(
        landed.iter().any(|action| action == "land"),
        "a task that touched a protected path lands like any other: {landed:?}"
    );
}

/// Facts for task A, whose log knows pull request 7, from a forge where
/// `open` says whether it is found open and `look`/`merged` script the rest.
fn live_pr_facts(open: bool, merged: bool, look: Option<bool>) -> PrFacts {
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    log.push(ev(
        50,
        EventKind::TaskPrOpened {
            task: String::from("A"),
            number: 7,
            url: String::from("https://example.invalid/pull/7"),
            head: String::from("shprd/r1/A"),
        },
    ));
    let fixture = Fixture::new(log);
    let pr = Pr {
        number: 7,
        url: String::from("https://example.invalid/pull/7"),
        head: String::from("shprd/r1/A"),
    };
    let status = PrStatus {
        approved: false,
        checks_passed: Some(true),
        merged,
        head_sha: String::from("abc123"),
        checks_detail: Default::default(),
    };
    let forge = SharedFake::new(Vec::new());
    forge.with(|f| {
        f.set_status(7, status);
        if open {
            f.add_open(pr);
        }
        if let Some(open) = look {
            f.set_newest(PrLook {
                url: String::from("https://example.invalid/pull/7"),
                open,
            });
        }
    });
    let shared: SharedForge = Arc::new(forge);
    let facts = shprd_server::LiveFacts::new(shared, Arc::new(|_state| BTreeSet::new()));
    let state = fixture.state();
    let task = state.tasks.get("A").expect("task A");
    facts.pr(task, &state).expect("the forge answered")
}

#[test]
fn a_stalled_gap_restarts_the_idle_clock_and_a_host_error_is_unknown_not_empty() {
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    let fixture = Fixture::new(log);
    let shared: SharedForge = Arc::new(SharedFake::new(Vec::new()));
    let answer: Arc<std::sync::Mutex<Option<BTreeSet<String>>>> =
        Arc::new(std::sync::Mutex::new(Some(BTreeSet::from([
            "A".to_string()
        ]))));
    let reading_answer = Arc::clone(&answer);
    let facts = shprd_server::LiveFacts::new(shared, Arc::new(|_state| BTreeSet::new()))
        .with_reading(Arc::new(move |_state| {
            let idle = reading_answer.lock().expect("lock").clone()?;
            Some((idle.clone(), idle, BTreeMap::new(), BTreeMap::new()))
        }));
    let state = fixture.state();
    let first = facts.reading(&state, 1_000).expect("read");
    assert_eq!(first.idle.get("A"), Some(&1_000));
    // A pass later, in step: the clock keeps its first sighting.
    let second = facts.reading(&state, 16_000).expect("read");
    assert_eq!(second.idle.get("A"), Some(&1_000));
    // The host cannot be asked: unknown, never "nothing is live"; the clocks
    // are left as they were.
    *answer.lock().expect("lock") = None;
    assert!(facts.reading(&state, 31_000).is_none());
    // Passes stalled for minutes: two sightings that far apart prove nothing
    // about the time between them, so the clock starts over.
    *answer.lock().expect("lock") = Some(BTreeSet::from(["A".to_string()]));
    let third = facts.reading(&state, 400_000).expect("read");
    assert_eq!(third.idle.get("A"), Some(&400_000));
}

#[test]
fn an_open_pull_request_keeps_its_number_head_and_checks() {
    let facts = live_pr_facts(true, false, Some(true));
    assert!(facts.open && !facts.merged);
    assert_eq!(facts.number, Some(7));
    assert_eq!(facts.head.as_deref(), Some("abc123"));
    assert_eq!(facts.checks, Some(true));
}

#[test]
fn a_pull_request_without_a_checks_verdict_carries_since_when_and_why() {
    // NS5 / NC5: the facts say how long the checks have had no verdict, which
    // checks are unfinished, or that none exist; the clock is kept across
    // passes and cleared once a verdict arrives.
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    let fixture = Fixture::new(log);
    let pr = Pr {
        number: 7,
        url: String::from("https://example.invalid/pull/7"),
        head: String::from("shprd/r1/A"),
    };
    let forge = SharedFake::new(Vec::new());
    let status = |checks_passed, none_reported, unfinished: &[&str]| PrStatus {
        approved: false,
        checks_passed,
        merged: false,
        head_sha: String::from("abc123"),
        checks_detail: shprd_git::forge::ChecksDetail {
            none_reported,
            unfinished: unfinished.iter().map(|name| (*name).to_string()).collect(),
            ..Default::default()
        },
    };
    forge.with(|f| {
        f.add_open(pr);
        f.set_status(7, status(None, false, &["ci"]));
    });
    let probe = Arc::new(forge);
    let shared: SharedForge = probe.clone();
    let facts = shprd_server::LiveFacts::new(shared, Arc::new(|_state| BTreeSet::new()));
    let state = fixture.state();
    let task = state.tasks.get("A").expect("task A");
    let first = facts.pr(task, &state).expect("the forge answered");
    let since = first.checks_since_ms.expect("the clock started");
    assert_eq!(first.checks_unfinished, ["ci"]);
    assert!(!first.checks_none_reported);
    std::thread::sleep(std::time::Duration::from_millis(5));
    let second = facts.pr(task, &state).expect("the forge answered");
    assert_eq!(second.checks_since_ms, Some(since), "kept across passes");
    probe.with(|f| f.set_status(7, status(None, true, &[])));
    let none = facts.pr(task, &state).expect("the forge answered");
    assert!(none.checks_none_reported && none.checks_unfinished.is_empty());
    probe.with(|f| f.set_status(7, status(Some(true), false, &[])));
    let done = facts.pr(task, &state).expect("the forge answered");
    assert_eq!(done.checks_since_ms, None, "a verdict ends the wait");
}

#[test]
fn a_closed_unmerged_pull_request_is_no_pull_request_so_a_fresh_one_opens() {
    let facts = live_pr_facts(false, false, Some(false));
    assert_eq!(facts, PrFacts::default());
}

#[test]
fn a_merged_pull_request_is_recorded_as_landed() {
    let facts = live_pr_facts(false, true, Some(false));
    assert!(facts.merged && !facts.open);
    assert_eq!(facts.number, Some(7));
}

/// A repository whose task branch is two commits ahead of the copy on its
/// remote: `(guard, repo path, remote tip, local tip)`. The remote holds `main`,
/// the integration branch and the first commit of the task branch.
fn repo_ahead_of_remote() -> (TempDir, PathBuf, String, String) {
    let temp = TempDir::new().expect("temp dir");
    let remote = temp.path().join("remote.git");
    let repo = temp.path().join("work");
    std::fs::create_dir_all(&remote).expect("mkdir remote");
    git_in(&remote, &["init", "-q", "--bare", "-b", "main"]);
    std::fs::create_dir_all(&repo).expect("mkdir repo");
    git_in(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "a\n").expect("write");
    git_in(&repo, &["add", "a.txt"]);
    git_in(&repo, &["commit", "-q", "-m", "base"]);
    git_in(&repo, &["branch", "integration/m8"]);
    git_in(
        &repo,
        &["remote", "add", "origin", &remote.display().to_string()],
    );
    git_in(&repo, &["checkout", "-q", "-b", "shprd/r1/A"]);
    std::fs::write(repo.join("a.txt"), "one\n").expect("write");
    git_in(&repo, &["commit", "-q", "-am", "first"]);
    let remote_tip = git_in(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    git_in(
        &repo,
        &[
            "push",
            "-q",
            "origin",
            "main",
            "integration/m8",
            "shprd/r1/A",
        ],
    );
    std::fs::write(repo.join("a.txt"), "two\n").expect("write");
    git_in(&repo, &["commit", "-q", "-am", "second"]);
    let local_tip = git_in(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    (temp, repo, remote_tip, local_tip)
}

/// SHP-63: the log says pull request 313 is open, the forge closed it, and the
/// branch is ahead of the remote. The landing pushes the branch, opens a fresh
/// pull request for the current head, and the person's approval carries over.
#[test]
fn a_recorded_open_pull_request_the_forge_closed_gets_a_fresh_one_with_the_approval_kept() {
    let (guard, work, remote_tip, local_tip) = repo_ahead_of_remote();
    let mut log = vec![started()];
    log.extend(ready_task(
        2,
        "A",
        &local_tip,
        &work.display().to_string(),
        "shprd/r1/A",
        313,
    ));
    log.push(Event {
        actor: Actor::Human,
        ..ev(
            20,
            EventKind::TaskApproved {
                task: "A".to_string(),
                number: 313,
                head_sha: local_tip.clone(),
            },
        )
    });
    let fixture = Fixture::new(log);
    let forge = Arc::new(SharedFake::new(Vec::new()));
    forge.with(|f| {
        // #313 is closed unmerged, at the commit the remote still holds.
        f.set_status(
            313,
            PrStatus {
                approved: true,
                checks_passed: Some(false),
                merged: false,
                head_sha: remote_tip.clone(),
                checks_detail: Default::default(),
            },
        );
        f.set_newest(PrLook {
            url: String::from("https://example.invalid/pull/313"),
            open: false,
        });
        // The fresh pull request is number 1 in the fake.
        f.set_status(
            1,
            PrStatus {
                approved: false,
                checks_passed: Some(true),
                merged: false,
                head_sha: local_tip.clone(),
                checks_detail: Default::default(),
            },
        );
    });
    let shared: SharedForge = forge.clone();
    let facts: Arc<dyn FactsSource> = Arc::new(shprd_server::LiveFacts::new(
        shared.clone(),
        Arc::new(|_state| BTreeSet::new()),
    ));
    let worker = fixture.worker(
        facts,
        shared,
        config(shprd_core::config::MergePolicy::Ask),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    // The log lives in the fixture's repo; the task's worktree is `work`.
    let report = worker.tick().expect("the pass ran");
    let actions: Vec<String> = report.steps.iter().map(|s| s.action.clone()).collect();
    assert!(
        actions.iter().any(|a| a == "land"),
        "the land step ran on the closed record: {actions:?}"
    );
    let calls = forge.calls();
    assert!(
        calls.iter().any(|c| c.starts_with("create ")),
        "a fresh pull request was opened: {calls:?}"
    );
    // The branch was pushed before the pull request was opened.
    let there = git_in(&work, &["ls-remote", "origin", "refs/heads/shprd/r1/A"]);
    assert!(
        there.starts_with(&local_tip),
        "the remote branch is at the local head {local_tip}: {there}"
    );
    let state = fixture.state();
    let task = state.tasks.get("A").expect("task A");
    let pr = task.pr.as_ref().expect("a pull request is recorded");
    assert_eq!(pr.number, 1, "the record names the fresh pull request");
    assert_eq!(task.approved_head.as_deref(), Some(local_tip.as_str()));
    drop(guard);
}

/// MS6 / MC1: a task re-reviewed at a new commit keeps the pull request its
/// earlier attempt opened. The pull request is still at the commit before it,
/// with no checks verdict (cancelled-only, or a workflow that never
/// registered). The pass lands, so the branch is pushed, and the pull request
/// then carries the new commit instead of waiting for ever on the old one.
#[test]
fn a_pull_request_at_an_old_head_with_no_verdict_is_pushed_on_the_landing() {
    let (guard, work, remote_tip, local_tip) = repo_ahead_of_remote();
    assert_ne!(remote_tip, local_tip);
    let mut log = vec![started()];
    log.extend(ready_task(
        2,
        "A",
        &local_tip,
        &work.display().to_string(),
        "shprd/r1/A",
        7,
    ));
    let fixture = Fixture::new(log);
    let forge = Arc::new(SharedFake::new(vec![(
        Pr {
            number: 7,
            url: String::from("https://example.invalid/pull/7"),
            head: String::from("shprd/r1/A"),
        },
        PrStatus {
            approved: false,
            // No verdict: running, cancelled-only or nothing at all.
            checks_passed: None,
            merged: false,
            // The forge still shows the commit the earlier push left there.
            head_sha: remote_tip.clone(),
            checks_detail: Default::default(),
        },
    )]));
    // The forge follows the push the landing makes: after it, the pull request
    // is at the new commit with no verdict yet, so the landing waits there.
    let shared: SharedForge = Arc::new(FollowsPush {
        inner: Arc::clone(&forge),
        number: 7,
        pushed: local_tip.clone(),
    });
    let facts: Arc<dyn FactsSource> = Arc::new(shprd_server::LiveFacts::new(
        shared.clone(),
        Arc::new(|_state| BTreeSet::new()),
    ));
    let worker = fixture.worker(
        facts,
        shared,
        config(shprd_core::config::MergePolicy::Checks),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    let report = worker.tick().expect("the pass ran");
    let actions: Vec<String> = report.steps.iter().map(|s| s.action.clone()).collect();
    assert!(
        actions.iter().any(|a| a == "land"),
        "the land step ran, so the new commit is pushed: {actions:?}"
    );
    assert!(
        report
            .steps
            .iter()
            .find(|s| s.action == "land")
            .is_some_and(|s| s.ok),
        "{:?}",
        report.steps
    );
    let there = git_in(&work, &["ls-remote", "origin", "refs/heads/shprd/r1/A"]);
    assert!(
        there.starts_with(&local_tip),
        "the remote branch is at the reviewed head {local_tip}: {there}"
    );
    let state = fixture.state();
    assert_eq!(
        state.tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Passed),
        "it waits for the new commit's checks, which are not green yet"
    );
    // And a card, if the new commit's checks never settle, would name it.
    drop(guard);
}

/// MS6: the wait for a checks verdict is timed at the commit a landing would
/// push, not at the forge's head, so a card names the commit that would land.
#[test]
fn the_checks_clock_is_kept_at_the_commit_the_landing_pushes() {
    let mut log = vec![started()];
    log.extend(ready(2, "abc123"));
    let fixture = Fixture::new(log);
    let pr = Pr {
        number: 7,
        url: String::from("https://example.invalid/pull/7"),
        head: String::from("shprd/r1/A"),
    };
    let forge = SharedFake::new(Vec::new());
    forge.with(|f| {
        f.add_open(pr);
        f.set_status(
            7,
            PrStatus {
                approved: false,
                checks_passed: None,
                merged: false,
                head_sha: String::from("0ldhead"),
                checks_detail: Default::default(),
            },
        );
    });
    let shared: SharedForge = Arc::new(forge);
    let facts = shprd_server::LiveFacts::new(shared, Arc::new(|_state| BTreeSet::new()));
    let state = fixture.state();
    let task = state.tasks.get("A").expect("task A");
    let timed = facts
        .pr_at(task, &state, Some("abc123"))
        .expect("the forge answered");
    let since = timed.checks_since_ms.expect("the clock started");
    let again = facts
        .pr_at(task, &state, Some("abc123"))
        .expect("the forge answered");
    assert_eq!(again.checks_since_ms, Some(since), "kept across passes");
    std::thread::sleep(std::time::Duration::from_millis(5));
    // A new tip is a new wait: a card raised for the old head was about work
    // that will not land.
    let moved = facts
        .pr_at(task, &state, Some("def456"))
        .expect("the forge answered");
    assert!(moved.checks_since_ms.is_some_and(|at| at > since));
}

/// SHP-63: a forge that cannot say which pull request is newest has not said
/// the recorded one is closed, so the record is kept.
#[test]
fn a_recorded_pull_request_is_kept_when_the_newest_look_is_empty() {
    let facts = live_pr_facts(false, false, None);
    assert_eq!(facts.number, Some(7));
}

/// The forge's positive word that the newest pull request is closed records
/// the recorded one as no pull request.
#[test]
fn a_recorded_pull_request_the_newest_look_calls_closed_reads_as_none() {
    let facts = live_pr_facts(false, false, Some(false));
    assert_eq!(facts, PrFacts::default());
}

/// A forge that lags and still calls the newest pull request open keeps the
/// recorded one.
#[test]
fn a_recorded_pull_request_the_newest_look_calls_open_is_kept() {
    let facts = live_pr_facts(false, false, Some(true));
    assert_eq!(facts.number, Some(7));
}

/// A worktree on a task branch that did its own work, and the integration branch
/// it forked from: `(guard, path, reviewed sha)`. The test then moves it.
fn moved_branch() -> (TempDir, String, String) {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path();
    git_in(path, &["init", "-b", "main"]);
    git_in(path, &["commit", "--allow-empty", "-m", "start"]);
    git_in(path, &["branch", "integration/m8"]);
    git_in(path, &["checkout", "-b", "task"]);
    std::fs::write(path.join("own.txt"), "mine\n").expect("write");
    git_in(path, &["add", "own.txt"]);
    git_in(path, &["commit", "-m", "task work"]);
    let reviewed = git_in(path, &["rev-parse", "HEAD"]).trim().to_string();
    git_in(path, &["checkout", "integration/m8"]);
    std::fs::write(path.join("other.txt"), "theirs\n").expect("write");
    git_in(path, &["add", "other.txt"]);
    git_in(path, &["commit", "-m", "integration moves"]);
    git_in(path, &["checkout", "task"]);
    let shown = path.display().to_string();
    (dir, shown, reviewed)
}

#[test]
fn a_merge_of_the_integration_branch_alone_re_pins_the_review_and_says_so() {
    // SHP-118: only integration was merged in after the review, so the task's
    // diff is the one that was reviewed: the pass moves the pin, records it, and
    // raises no 'new commits' card.
    let (guard, path, reviewed) = moved_branch();
    git_in(guard.path(), &["merge", "--no-edit", "integration/m8"]);
    let head = git_in(guard.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    assert_ne!(reviewed, head);
    let mut log = vec![started()];
    log.extend(ready_task(2, "A", &reviewed, &path, "task", 1));
    let fixture = Fixture::plain(log);
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(SharedFake::new(vec![])),
        config(shprd_core::config::MergePolicy::Ask),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.tick().expect("the pass ran");
    let events = fixture.events();
    let repinned: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ReviewRepinned { from, head, .. } => Some((from.clone(), head.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(repinned, vec![(reviewed, head.clone())]);
    let state = fixture.state();
    let task = state.tasks.get("A").expect("task A");
    assert_eq!(shprd_core::rules::reviewed_head(task), Some(head.as_str()));
    assert!(
        !state
            .escalations
            .iter()
            .any(|e| e.body.contains("new commits after its review")),
        "no card for a merge that changed nothing"
    );
}

/// SHP-19: a passed task whose branch moved gets a card; the worker's re-report
/// at the new head clears it and the next pass starts the review for that head.
#[test]
fn a_re_report_on_a_passed_task_starts_a_review_at_the_new_head() {
    let (guard, path, reviewed) = moved_branch();
    std::fs::write(guard.path().join("own.txt"), "mine, changed\n").expect("write");
    git_in(guard.path(), &["commit", "-a", "-m", "more task work"]);
    let new_head = git_in(guard.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    assert_ne!(reviewed, new_head);
    let mut log = vec![started()];
    log.extend(ready_task(2, "A", &reviewed, &path, "task", 1));
    let fixture = Fixture::plain(log);
    fixture
        .settings("version = 1\n\n[roles.reviewer]\nagent = \"codex\"\nmodel = \"gpt-5-codex\"\n");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&calls);
    let review: shprd_server::Reviewer = Arc::new(move |_repo: &Path, task: &str| {
        recorded
            .lock()
            .map_err(|_| String::from("the call log is poisoned"))?
            .push(task.to_string());
        Ok(format!("started a reviewer on {task}"))
    });
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(SharedFake::new(vec![])),
        config(shprd_core::config::MergePolicy::Ask),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.review = Some(review);

    // Before the re-report: a passed task with new commits raises its card and
    // starts no review.
    worker.tick().expect("the first pass ran");
    let has_card = |fixture: &Fixture| {
        fixture.state().escalations.iter().any(|e| {
            e.body.contains("new commits after its review")
                && !fixture.state().dismissed_needs.contains(&e.seq)
        })
    };
    assert!(has_card(&fixture), "the moved branch raises its card");
    assert!(calls.lock().expect("the call log").is_empty());

    // The worker re-reports at the new head: the orchestrator's report is
    // accepted on the passed task.
    let report = EventKind::Reported {
        task: String::from("A"),
        attempt: 1,
        status: ReportStatus::Completed,
        summary: String::from("more work"),
        tests: Vec::new(),
        checks: vec![CheckReport {
            gate: String::from("tests"),
            command: String::from("cargo test"),
            exit_code: Some(0),
            output_tail: String::new(),
            pre_existing: None,
        }],
        changed_paths: Vec::new(),
        commit: Some(new_head.clone()),
        skills_used: Vec::new(),
        proofs: Vec::new(),
    };
    let log_path = fixture.repo.join(".shprd").join("events.jsonl");
    let mut log = EventLog::open(&log_path).expect("open the log");
    log.append(Actor::Orchestrator, report, &SystemClock)
        .expect("the re-report is accepted on a passed task");
    drop(log);
    assert_eq!(
        fixture.state().tasks.get("A").map(|t| t.status),
        Some(shprd_core::state::TaskStatus::Reported)
    );

    // The next pass starts the review for the new head and the card is gone.
    let report = worker.tick().expect("the second pass ran");
    assert!(
        report.steps.iter().any(|s| s.action == "review" && s.ok),
        "{:?}",
        report.steps
    );
    assert_eq!(*calls.lock().expect("the call log"), vec!["A".to_string()]);
    assert!(!has_card(&fixture), "the card clears once the review runs");
}

#[test]
fn a_commit_of_the_tasks_own_after_the_review_is_not_re_pinned() {
    let (guard, path, reviewed) = moved_branch();
    std::fs::write(guard.path().join("own.txt"), "mine, changed\n").expect("write");
    git_in(guard.path(), &["commit", "-a", "-m", "more task work"]);
    let mut log = vec![started()];
    log.extend(ready_task(2, "A", &reviewed, &path, "task", 1));
    let fixture = Fixture::plain(log);
    let worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(SharedFake::new(vec![])),
        config(shprd_core::config::MergePolicy::Ask),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.tick().expect("the pass ran");
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(event.kind, EventKind::ReviewRepinned { .. })),
        "a new commit of the task's own needs a new review"
    );
}

/// NS17 and NS3: an ask whose clock runs out leaves the board with no event, so
/// the pass publishes a change for it, and the pass runs the watchdog's sweep.
#[test]
fn a_pass_publishes_when_an_ask_expires_and_runs_the_sweep() {
    let expires = SystemClock.now_ms() + 1_500;
    let mut log = vec![started(), added(2, "A")];
    log.push(ev(
        3,
        EventKind::AskRaised {
            task: String::from("A"),
            ask: String::from("a1"),
            ask_kind: shprd_core::ask::AskKind::Permission,
            text: String::from("Run: cargo test"),
            options: vec![String::from("Allow"), String::from("Deny")],
            created_at_ms: 1,
            expires_at_ms: Some(expires),
        },
    ));
    let fixture = Fixture::new(log);
    let forge: SharedForge = Arc::new(SharedFake::new(Vec::new()));
    let state_dir = shprd_server::state_dir(&shprd_server::state_home(&fixture.home, None));
    let hub = Hub::touching(&state_dir);
    let swept = Arc::new(Mutex::new(0_u32));
    let counter = Arc::clone(&swept);
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        forge,
        config(shprd_core::config::MergePolicy::Ask),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.hub = hub;
    worker.sweep_asks = Some(Arc::new(move |_repo: &std::path::Path| {
        *counter.lock().expect("lock") += 1;
        Vec::new()
    }));
    let stamp = || {
        shprd_server::changes::Touch::read(&state_dir).map(|held| held.stamp.unwrap_or(held.at_ms))
    };
    worker.tick().expect("the first pass");
    worker.tick().expect("the second pass");
    let before = stamp();
    std::thread::sleep(std::time::Duration::from_millis(1_700));
    worker.tick().expect("the pass after the expiry");
    assert_ne!(stamp(), before, "an expired ask must publish a change");
    assert_eq!(*swept.lock().expect("lock"), 3, "the sweep runs every pass");
}

/// A task A the person took as it is (attempt 1, head returned first), whose
/// landing then clashed with later work on `shared.txt` and was redone as
/// attempt 2 by merging the latest base and resolving the clash. With
/// `extra`, the redo also reworks a file of its own.
///
/// Returns the fixture, the accepted head and the redo head.
#[derive(Clone, Copy, PartialEq)]
enum Redo {
    /// The base merges with no conflict.
    Clean,
    /// The base clashes and the worker writes the resolution.
    Resolved,
    /// A resolution and other code besides.
    Extra,
    /// No new commit at all: the redo is the accepted head again.
    Nothing,
}

fn taken_as_is_then_redone(redo_kind: Redo) -> (Fixture, String, String) {
    let extra = redo_kind == Redo::Extra;
    let fixture = Fixture::plain(vec![started()]);
    let repo = &fixture.repo;
    git_in(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("shared.txt"), "base\n").expect("seed");
    std::fs::write(repo.join("own.txt"), "base\n").expect("seed");
    git_in(repo, &["add", "."]);
    git_in(repo, &["commit", "-m", "seed"]);
    git_in(repo, &["branch", "integration/m8", "main"]);
    let tree = fixture.home.join("wt-A");
    git_in(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            "shprd/r1/A",
            &tree.display().to_string(),
            "main",
        ],
    );
    if !matches!(redo_kind, Redo::Clean | Redo::Nothing) {
        std::fs::write(tree.join("shared.txt"), "mine\n").expect("work");
    }
    std::fs::write(tree.join("own.txt"), "own work\n").expect("work");
    git_in(&tree, &["add", "."]);
    git_in(&tree, &["commit", "-m", "work of A"]);
    let accepted = git_in(&tree, &["rev-parse", "HEAD"]);
    // Work that landed after A was cut, on the same line.
    std::fs::write(repo.join("shared.txt"), "theirs\n").expect("landed");
    git_in(repo, &["commit", "-am", "main moves"]);
    git_in(repo, &["branch", "-f", "integration/m8", "main"]);
    for (actor, kind) in [
        (Actor::Engine, added(2, "A").kind),
        (
            Actor::Engine,
            EventKind::Spawned {
                task: String::from("A"),
                attempt: 1,
                agent: String::from("claude"),
                model: None,
                worktree: tree.display().to_string(),
                branch: String::from("shprd/r1/A"),
            },
        ),
        (Actor::Engine, handed_in_attempt(4, 1).remove(1).kind),
        (
            Actor::Engine,
            EventKind::ReviewRequested {
                task: String::from("A"),
                attempt: 1,
                reviewer: String::from("codex"),
                degraded: false,
                note: None,
                head: Some(accepted.clone()),
            },
        ),
        (Actor::Engine, review_failed(6, "A", 1, 5).kind),
        (
            Actor::Human,
            EventKind::Override {
                task: String::from("A"),
                rule: shprd_core::rules::INTEGRATE_AFTER_FAILED_GATE.to_string(),
                reason: String::from("take it as it is"),
                attempt: None,
                gate: None,
            },
        ),
        (
            Actor::Engine,
            EventKind::GateFailed {
                task: String::from("A"),
                attempt: 1,
                gate: shprd_core::rules::LANDING_CONFLICT_GATE.to_string(),
                findings: vec![shprd_core::event::Finding {
                    severity: shprd_core::event::Severity::Major,
                    title: String::from("clashed with work that landed after it"),
                    location: None,
                    detail: String::new(),
                }],
                source: None,
            },
        ),
    ] {
        append(&fixture, actor, kind);
    }
    // The redo: merge the latest base and resolve the clash.
    if redo_kind != Redo::Nothing {
        let _ = std::process::Command::new("git")
            .args(["merge", "--no-edit", "main"])
            .current_dir(&tree)
            .env("GIT_AUTHOR_NAME", "shprd tests")
            .env("GIT_AUTHOR_EMAIL", "tests@example.invalid")
            .env("GIT_COMMITTER_NAME", "shprd tests")
            .env("GIT_COMMITTER_EMAIL", "tests@example.invalid")
            .output();
    }
    if !matches!(redo_kind, Redo::Clean | Redo::Nothing) {
        std::fs::write(tree.join("shared.txt"), "mine and theirs\n").expect("resolve");
        git_in(&tree, &["add", "."]);
        git_in(&tree, &["commit", "-m", "Merge main, resolve the clash"]);
    }
    if extra {
        std::fs::write(tree.join("own.txt"), "own work, reworked\n").expect("extra");
        git_in(&tree, &["commit", "-am", "also reworked"]);
    }
    let redo = git_in(&tree, &["rev-parse", "HEAD"]);
    append(
        &fixture,
        Actor::Engine,
        EventKind::Spawned {
            task: String::from("A"),
            attempt: 2,
            agent: String::from("claude"),
            model: None,
            worktree: tree.display().to_string(),
            branch: String::from("shprd/r1/A"),
        },
    );
    let reported = handed_in_attempt(10, 2).remove(1);
    append(&fixture, reported.actor, reported.kind);
    fixture
        .settings("version = 1\n\n[roles.reviewer]\nagent = \"codex\"\nmodel = \"gpt-5-codex\"\n");
    (fixture, accepted, redo)
}

fn reviewer_calls() -> (shprd_server::Reviewer, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&calls);
    let review: shprd_server::Reviewer = Arc::new(move |_repo: &Path, task: &str| {
        recorded
            .lock()
            .map_err(|_| String::from("the call log is poisoned"))?
            .push(task.to_string());
        Ok(format!("started a reviewer on {task}"))
    });
    (review, calls)
}

#[test]
fn a_taken_as_is_redo_that_only_merged_cleanly_keeps_the_persons_decision() {
    let (fixture, accepted, redo) = taken_as_is_then_redone(Redo::Clean);
    let (review, calls) = reviewer_calls();
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Checks),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.review = Some(review);
    let report = worker.tick().expect("the pass ran");
    assert!(report.ok(), "{:?}", report.steps);
    assert!(
        calls.lock().expect("calls").is_empty(),
        "no reviewer runs on a redo that changed nothing of its own"
    );
    let events = fixture.events();
    let carried = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ReviewCarriedOver {
                attempt,
                decision_seq,
                accepted_head,
                head,
                ..
            } => Some((
                event.actor.clone(),
                *attempt,
                *decision_seq,
                accepted_head.clone(),
                head.clone(),
            )),
            _ => None,
        })
        .expect("the carry-over is on the log");
    assert_eq!(carried, (Actor::Engine, 2, 7, accepted, redo.clone()));
    let state = fixture.state();
    assert!(
        state.escalations.is_empty(),
        "no new card: {:?}",
        state.escalations
    );
    let task = &state.tasks["A"];
    assert_eq!(task.status, shprd_core::state::TaskStatus::Passed);
    shprd_core::rules::may_land(task, &redo).expect("it may land at the redo head");
}

#[test]
fn a_taken_as_is_redo_with_no_new_commit_is_not_carried_over() {
    let (fixture, accepted, redo) = taken_as_is_then_redone(Redo::Nothing);
    assert_eq!(accepted, redo, "the redo made no commit");
    let (review, calls) = reviewer_calls();
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Checks),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.review = Some(review);
    let report = worker.tick().expect("the pass ran");
    assert!(report.ok(), "{:?}", report.steps);
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(event.kind, EventKind::ReviewCarriedOver { .. })),
        "a redo that did nothing about the clash carries nothing over"
    );
    assert_eq!(*calls.lock().expect("calls"), vec![String::from("A")]);
}

#[test]
fn a_taken_as_is_redo_that_wrote_a_conflict_resolution_is_reviewed() {
    let (fixture, _, _) = taken_as_is_then_redone(Redo::Resolved);
    let (review, calls) = reviewer_calls();
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Checks),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.review = Some(review);
    let report = worker.tick().expect("the pass ran");
    assert!(report.ok(), "{:?}", report.steps);
    assert_eq!(*calls.lock().expect("calls"), vec![String::from("A")]);
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(event.kind, EventKind::ReviewCarriedOver { .. })),
        "the worker's resolution of a conflicted file is never carried over unreviewed"
    );
}

#[test]
fn a_tag_named_like_the_tasks_branch_does_not_stand_in_for_its_tip() {
    let (fixture, _accepted, redo) = taken_as_is_then_redone(Redo::Clean);
    // A tag of the same name on another commit would win a bare branch name.
    git_in(&fixture.repo, &["tag", "shprd/r1/A", "main"]);
    let (review, calls) = reviewer_calls();
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Checks),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.review = Some(review);
    let report = worker.tick().expect("the pass ran");
    assert!(report.ok(), "{:?}", report.steps);
    let carried_head = fixture.events().iter().find_map(|event| match &event.kind {
        EventKind::ReviewCarriedOver { head, .. } => Some(head.clone()),
        _ => None,
    });
    assert_eq!(
        carried_head,
        Some(redo),
        "the carry-over is judged at the branch's own tip"
    );
    assert!(calls.lock().expect("calls").is_empty());
}

#[test]
fn a_taken_as_is_redo_that_also_changed_other_code_is_reviewed() {
    let (fixture, _, _) = taken_as_is_then_redone(Redo::Extra);
    let (review, calls) = reviewer_calls();
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Checks),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.review = Some(review);
    let report = worker.tick().expect("the pass ran");
    assert!(report.ok(), "{:?}", report.steps);
    assert_eq!(*calls.lock().expect("calls"), vec![String::from("A")]);
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(event.kind, EventKind::ReviewCarriedOver { .. })),
        "the decision does not cover the extra change"
    );
}

#[test]
fn the_engines_close_of_a_no_checks_card_is_legal_once_and_an_agent_cannot_use_it() {
    let mut log = vec![started(), added(2, "A")];
    log.extend(handed_in(3));
    let ask = shprd_core::gate::checks_stuck_ask("A-commit", 1);
    log.push(ev(
        5,
        EventKind::AskRaised {
            task: String::from("A"),
            ask: ask.clone(),
            ask_kind: shprd_core::ask::AskKind::Question,
            text: String::from("A has no checks"),
            options: shprd_core::gate::CHECKS_STUCK_OPTIONS
                .iter()
                .map(|c| (*c).to_string())
                .collect(),
            created_at_ms: 1_000,
            expires_at_ms: None,
        },
    ));
    let fixture = Fixture::new(log);
    let close = || EventKind::AskAnswered {
        task: String::from("A"),
        ask: ask.clone(),
        answer: String::from(shprd_core::state::CLOSED_CHECKS_STARTED),
    };
    // An agent cannot use the engine's close.
    let agent = Actor::Agent {
        id: String::from("claude"),
    };
    assert!(fixture.state().check_as(&agent, &close(), 2_000).is_err());
    assert!(fixture.state().asks.values().all(|a| a.answer.is_none()));
    // The engine closes it in one write.
    fixture
        .state()
        .check_as(&Actor::Engine, &close(), 2_000)
        .expect("the engine's close is legal");
    append(&fixture, Actor::Engine, close());
    // Closed once: a second close is refused as already answered.
    assert!(
        fixture
            .state()
            .check_as(&Actor::Engine, &close(), 2_000)
            .is_err()
    );
    let state = fixture.state();
    let record = state.asks.values().next().expect("the card");
    assert_eq!(
        record.answer.as_ref().map(|a| a.text.as_str()),
        Some(shprd_core::state::CLOSED_CHECKS_STARTED)
    );
}

/// SHP-178 (QC1/QS1/QD2): a "no checks" card is closed by the pass itself, in
/// one pass, once the pull request's checks have started. The close is the
/// engine's own write (not a person's answer), so it is legal, no step fails and
/// no "keeps failing" card follows; the next pass has nothing left to close.
#[test]
fn a_pass_closes_the_no_checks_card_once_checks_start() {
    let (guard, work, tip) = real_tip_on_branch();
    let mut log = vec![started()];
    log.extend(ready_task(2, "A", &tip, &work, "shprd/r1/A", 7));
    let ask = shprd_core::gate::checks_stuck_ask(&tip, 1);
    log.push(ev(
        9,
        EventKind::AskRaised {
            task: String::from("A"),
            ask: ask.clone(),
            ask_kind: shprd_core::ask::AskKind::Question,
            text: String::from("A has no checks"),
            options: shprd_core::gate::CHECKS_STUCK_OPTIONS
                .iter()
                .map(|c| (*c).to_string())
                .collect(),
            created_at_ms: 1_000,
            expires_at_ms: None,
        },
    ));
    let fixture = Fixture::new(log);
    let forge = SharedFake::new(Vec::new());
    forge.with(|f| {
        f.add_open(Pr {
            number: 7,
            url: String::from("https://example.invalid/pull/7"),
            head: String::from("shprd/r1/A"),
        });
        // Checks now exist and are running: no verdict, and "none reported" is off.
        f.set_status(
            7,
            PrStatus {
                approved: false,
                checks_passed: None,
                merged: false,
                head_sha: tip.clone(),
                checks_detail: Default::default(),
            },
        );
    });
    let shared: SharedForge = Arc::new(forge);
    let facts: Arc<dyn FactsSource> = Arc::new(shprd_server::LiveFacts::new(
        shared.clone(),
        Arc::new(|_state| BTreeSet::new()),
    ));
    let worker = fixture.worker(
        facts,
        shared,
        config(shprd_core::config::MergePolicy::Checks),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    let report = worker.tick().expect("the pass ran");
    let close = report
        .steps
        .iter()
        .find(|s| s.action == "checks_stuck_close")
        .unwrap_or_else(|| panic!("the close step ran: {:?}", report.steps));
    assert!(close.ok, "the close was accepted: {close:?}");
    assert!(
        report.steps.iter().all(|s| s.ok),
        "no step failed: {:?}",
        report.steps
    );
    let state = fixture.state();
    let record = state.asks.values().find(|a| a.id == ask).expect("the card");
    assert_eq!(
        record.answer.as_ref().map(|a| a.text.as_str()),
        Some(shprd_core::state::CLOSED_CHECKS_STARTED),
        "closed in one pass"
    );
    // The next pass has nothing to close and nothing fails.
    let again = worker.tick().expect("the second pass ran");
    assert!(
        again.steps.iter().all(|s| s.action != "checks_stuck_close"),
        "{:?}",
        again.steps
    );
    drop(guard);
}

/// SHP-16: a check that was only ever cancelled (no runner picked the job up)
/// is rerun by the engine itself, a bounded number of times, each one recorded in
/// the pass; no card is raised for the runner shortage while the reruns last.
#[test]
fn a_cancelled_no_runner_check_is_rerun_a_bounded_number_of_times_without_a_card() {
    let (guard, work, tip) = real_tip_on_branch();
    let mut log = vec![started()];
    log.extend(ready_task(2, "A", &tip, &work, "shprd/r1/A", 7));
    let fixture = Fixture::new(log);
    let forge = Arc::new(SharedFake::new(Vec::new()));
    forge.with(|f| {
        f.add_open(Pr {
            number: 7,
            url: String::from("https://example.invalid/pull/7"),
            head: String::from("shprd/r1/A"),
        });
        f.set_status(
            7,
            PrStatus {
                approved: false,
                checks_passed: None,
                merged: false,
                head_sha: tip.clone(),
                checks_detail: shprd_git::forge::ChecksDetail {
                    unfinished: vec![String::from("ci")],
                    cancelled: vec![String::from("ci")],
                    ..Default::default()
                },
            },
        );
    });
    let probe = forge.clone();
    let shared: SharedForge = forge;
    let facts: Arc<dyn FactsSource> = Arc::new(shprd_server::LiveFacts::new(
        shared.clone(),
        Arc::new(|_state| BTreeSet::new()),
    ));
    let worker = fixture.worker(
        facts,
        shared,
        config(shprd_core::config::MergePolicy::Checks),
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    let bound = shprd_core::gate::MAX_CHECKS_RERUNS as usize;
    for round in 1..=bound + 2 {
        let report = worker.tick().expect("the pass ran");
        assert!(report.steps.iter().all(|s| s.ok), "{:?}", report.steps);
        let reran = report
            .steps
            .iter()
            .filter(|s| s.action == "rerun_checks")
            .count();
        assert_eq!(reran, usize::from(round <= bound), "round {round}");
        if let Some(step) = report.steps.iter().find(|s| s.action == "rerun_checks") {
            assert!(
                step.detail.contains("reran cancelled checks ci"),
                "{step:?}"
            );
        }
    }
    let calls = probe
        .calls()
        .iter()
        .filter(|call| call.starts_with("rerun_cancelled 7"))
        .count();
    assert_eq!(calls, bound, "bounded");
    let logged = fixture
        .state()
        .tasks
        .values()
        .filter_map(|t| t.last_status.as_ref())
        .any(|status| status.message.contains("reran cancelled checks ci"));
    assert!(logged, "the rerun is recorded in the run's log");
    assert!(
        fixture.state().asks.is_empty(),
        "a runner shortage raises no card"
    );
    drop(guard);
}

/// A repository with no remote, on `main`, holding a ready-to-land task for
/// each `(id, file, body)`: its own worktree and branch cut from the seed, one
/// commit that writes `file`, handed in green and reviewed at that commit.
fn ready_repo(tasks: &[(&str, &str, &str)]) -> Fixture {
    let fixture = Fixture::plain(vec![started()]);
    let repo = &fixture.repo;
    git_in(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("shared.txt"), "base\n").expect("seed");
    git_in(repo, &["add", "shared.txt"]);
    git_in(repo, &["commit", "-m", "seed"]);
    git_in(repo, &["branch", "integration/m8", "main"]);
    for (id, file, body) in tasks {
        let tree = fixture.home.join(format!("wt-{id}"));
        let branch = format!("shprd/r1/{id}");
        git_in(
            repo,
            &[
                "worktree",
                "add",
                "-b",
                &branch,
                &tree.display().to_string(),
                "main",
            ],
        );
        std::fs::write(tree.join(file), body).expect("work");
        git_in(&tree, &["add", "."]);
        git_in(&tree, &["commit", "-m", &format!("work of {id}")]);
        let sha = git_in(&tree, &["rev-parse", "HEAD"]);
        // The verdict names its request's seq, so the first event takes the next.
        let seq = fixture.events().len() as u64 + 1;
        for event in ready_task(seq, id, &sha, &tree.display().to_string(), &branch, 1) {
            if !matches!(event.kind, EventKind::TaskPrOpened { .. }) {
                append(&fixture, event.actor, event.kind);
            }
        }
    }
    fixture
}

/// Moves `main` on after the tasks were cut: one commit writing `file`.
fn main_moves(fixture: &Fixture, file: &str, body: &str) {
    std::fs::write(fixture.repo.join(file), body).expect("landed work");
    git_in(&fixture.repo, &["add", file]);
    git_in(&fixture.repo, &["commit", "-m", "main moves"]);
}

fn update_worker(fixture: &Fixture, checks: &[&str]) -> Worker {
    let mut cfg = config(shprd_core::config::MergePolicy::Auto);
    cfg.gates.worker = checks.iter().map(|check| (*check).to_string()).collect();
    let mut worker = fixture.worker(
        Arc::new(Scripted::default()),
        Arc::new(NoForge),
        cfg,
        recording_start(Arc::new(Mutex::new(Vec::new()))),
    );
    worker.local = true;
    worker
}

/// Passes until every task in `ids` is integrated, at most `limit` of them.
fn tick_until_landed(fixture: &Fixture, worker: &Worker, ids: &[&str], limit: usize) {
    for _ in 0..limit {
        let _ = worker.tick();
        let state = fixture.state();
        if ids.iter().all(|id| {
            state
                .tasks
                .get(*id)
                .is_some_and(|task| task.status == shprd_core::state::TaskStatus::Integrated)
        }) {
            return;
        }
    }
}

fn gate_findings(fixture: &Fixture, gate: &str) -> Vec<String> {
    fixture
        .events()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::GateFailed {
                gate: name,
                findings,
                ..
            } if name == gate => Some(
                findings
                    .iter()
                    .map(|finding| format!("{} {}", finding.title, finding.detail))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .collect()
}

#[test]
fn a_task_behind_its_base_is_updated_checked_and_landed_with_no_card() {
    let fixture = ready_repo(&[("A", "a.txt", "a\n")]);
    main_moves(&fixture, "other.txt", "landed meanwhile\n");
    // The check only passes on the merged result: it needs the base's file.
    let worker = update_worker(&fixture, &["test -f other.txt && test -f a.txt"]);
    tick_until_landed(&fixture, &worker, &["A"], 6);
    let state = fixture.state();
    assert_eq!(
        state.tasks["A"].status,
        shprd_core::state::TaskStatus::Integrated,
        "{:?}",
        fixture.events().iter().map(|e| &e.kind).collect::<Vec<_>>()
    );
    assert!(gate_findings(&fixture, "integrate").is_empty());
    assert!(gate_findings(&fixture, "ci").is_empty());
    assert!(state.escalations.is_empty(), "{:?}", state.escalations);
    assert!(
        fixture
            .events()
            .iter()
            .any(|event| matches!(event.kind, EventKind::ReviewRepinned { .. })),
        "the review moved to the merged head, with no new review"
    );
    for file in ["a.txt", "other.txt"] {
        assert!(fixture.repo.join(file).exists(), "{file} landed on main");
    }
}

#[test]
fn an_update_whose_checks_fail_sends_the_task_back_with_the_output() {
    let fixture = ready_repo(&[("A", "a.txt", "a\n")]);
    main_moves(&fixture, "other.txt", "landed meanwhile\n");
    let worker = update_worker(&fixture, &["echo boom-after-merge >&2; exit 1"]);
    let _ = worker.tick();
    let failed = gate_findings(&fixture, "ci");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].contains("boom-after-merge"), "{failed:?}");
    let state = fixture.state();
    assert_ne!(
        state.tasks["A"].status,
        shprd_core::state::TaskStatus::Integrated,
        "a red merge does not land"
    );
    assert!(
        state.asks.values().all(|ask| ask.task != "A"),
        "no card for the person"
    );
}

/// The landing check also runs `cargo test -p <crate>` for each crate the task
/// changed: here fmt and lint stand-ins pass, but the changed crate's own test
/// fails, so the task is sent back with that test's output and does not land.
#[test]
fn an_update_whose_changed_crate_has_a_failing_test_is_sent_back_with_the_output() {
    let manifest = "[package]\nname = \"shprd_test_demo\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[lib]\npath = \"lib.rs\"\n";
    let fixture = ready_repo(&[("A", "Cargo.toml", manifest)]);
    main_moves(
        &fixture,
        "lib.rs",
        "#[test]\nfn breaks_in_its_own_crate() {\n    panic!(\"boom-in-crate-test\");\n}\n",
    );
    let worker = update_worker(&fixture, &["true"]);
    let _ = worker.tick();
    let failed = gate_findings(&fixture, "ci");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].contains("boom-in-crate-test"), "{failed:?}");
    assert_ne!(
        fixture.state().tasks["A"].status,
        shprd_core::state::TaskStatus::Integrated,
        "a task that breaks its crate's tests does not land"
    );
}

/// `tasks.check_timeout_mins` reaches the landing check's `run_gate`: with the
/// setting at one minute a check that runs for two is stopped at the minute and
/// the task is sent back naming the limit. A fixed limit (the default is an
/// hour) would let the check finish and the task land. It takes the minute.
#[test]
fn the_check_timeout_setting_is_the_limit_of_the_landing_check() {
    let fixture = ready_repo(&[("A", "a.txt", "a\n")]);
    main_moves(&fixture, "other.txt", "landed meanwhile\n");
    fixture.settings("version = 1\n\n[tasks]\ncheck_timeout_mins = 1\n");
    let worker = update_worker(&fixture, &["sleep 120"]);
    let started = std::time::Instant::now();
    let _ = worker.tick();
    let took = started.elapsed();
    let failed = gate_findings(&fixture, "ci");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(
        failed[0].contains("time limit of 60 seconds"),
        "the check was stopped at the setting's limit: {failed:?}"
    );
    assert!(failed[0].contains("tasks.check_timeout_mins"), "{failed:?}");
    assert!(
        took < std::time::Duration::from_secs(110),
        "stopped at the minute, not run to the end: {took:?}"
    );
    assert_ne!(
        fixture.state().tasks["A"].status,
        shprd_core::state::TaskStatus::Integrated,
        "a timed-out check does not land"
    );
}

#[test]
fn an_update_that_clashes_is_sent_back_with_the_files_and_what_landed() {
    let fixture = ready_repo(&[("A", "shared.txt", "mine\n")]);
    main_moves(&fixture, "shared.txt", "theirs\n");
    let before = git_in(&fixture.repo, &["rev-parse", "shprd/r1/A"]);
    let worker = update_worker(&fixture, &[]);
    let _ = worker.tick();
    let clashes = gate_findings(&fixture, "integrate");
    assert_eq!(clashes.len(), 1, "{clashes:?}");
    assert!(clashes[0].contains("shared.txt"), "{clashes:?}");
    assert!(clashes[0].contains("main moves"), "{clashes:?}");
    assert_eq!(
        git_in(&fixture.repo, &["rev-parse", "shprd/r1/A"]),
        before,
        "a clash leaves the branch as it was"
    );
    assert!(
        fixture.state().asks.values().all(|ask| ask.task != "A"),
        "no card for the person"
    );
}

const GENERATED: &str = "version = 1\n\n[tasks]\ngenerated_paths = \"lock.txt\\nsnapshots/**\"\ngenerated_command = \"echo rebuilt > lock.txt\"\n";

/// A task that wrote its own file, `task_files` and a lockfile in one commit,
/// then `main` moved the lockfile on.
fn generated_clash(settings: &str, task_files: &[(&str, &str)]) -> Fixture {
    let fixture = ready_repo(&[]);
    let tree = fixture.home.join("wt-A");
    let branch = "shprd/r1/A";
    git_in(
        &fixture.repo,
        &[
            "worktree",
            "add",
            "-b",
            branch,
            &tree.display().to_string(),
            "main",
        ],
    );
    std::fs::write(tree.join("a.txt"), "a\n").expect("work");
    std::fs::write(tree.join("lock.txt"), "task's lock\n").expect("lock");
    for (file, body) in task_files {
        std::fs::write(tree.join(file), body).expect("work");
    }
    git_in(&tree, &["add", "."]);
    git_in(&tree, &["commit", "-m", "work of A"]);
    let sha = git_in(&tree, &["rev-parse", "HEAD"]);
    let seq = fixture.events().len() as u64 + 1;
    for event in ready_task(seq, "A", &sha, &tree.display().to_string(), branch, 1) {
        if !matches!(event.kind, EventKind::TaskPrOpened { .. }) {
            append(&fixture, event.actor, event.kind);
        }
    }
    main_moves(&fixture, "lock.txt", "base's lock\n");
    fixture.settings(settings);
    fixture
}

#[test]
fn a_clash_only_in_generated_files_is_rebuilt_checked_and_landed_with_no_worker() {
    let fixture = generated_clash(GENERATED, &[]);
    // The check passes only on the rebuilt lockfile with the task's own work.
    let worker = update_worker(&fixture, &["grep -q rebuilt lock.txt && test -f a.txt"]);
    tick_until_landed(&fixture, &worker, &["A"], 6);
    let state = fixture.state();
    assert_eq!(
        state.tasks["A"].status,
        shprd_core::state::TaskStatus::Integrated,
        "{:?}",
        fixture.events().iter().map(|e| &e.kind).collect::<Vec<_>>()
    );
    assert_eq!(state.tasks["A"].attempts.len(), 1, "no new attempt");
    assert!(gate_findings(&fixture, "integrate").is_empty());
    assert!(gate_findings(&fixture, "ci").is_empty());
    assert!(state.escalations.is_empty(), "{:?}", state.escalations);
    assert_eq!(
        std::fs::read_to_string(fixture.repo.join("lock.txt")).expect("lock on main"),
        "rebuilt\n"
    );
    assert!(
        fixture.repo.join("a.txt").exists(),
        "the task's work landed"
    );
}

#[test]
fn a_clash_in_generated_and_other_files_goes_to_the_normal_clash_handling() {
    let fixture = generated_clash(GENERATED, &[("shared.txt", "mine\n")]);
    main_moves(&fixture, "shared.txt", "theirs\n");
    let before = git_in(&fixture.repo, &["rev-parse", "shprd/r1/A"]);
    let worker = update_worker(&fixture, &[]);
    let _ = worker.tick();
    let clashes = gate_findings(&fixture, "integrate");
    assert_eq!(clashes.len(), 1, "{clashes:?}");
    assert!(clashes[0].contains("shared.txt"), "{clashes:?}");
    assert_eq!(git_in(&fixture.repo, &["rev-parse", "shprd/r1/A"]), before);
}

#[test]
fn a_generated_clash_is_not_rebuilt_while_the_setting_is_empty() {
    let fixture = generated_clash("version = 1\n", &[]);
    let worker = update_worker(&fixture, &[]);
    let _ = worker.tick();
    let clashes = gate_findings(&fixture, "integrate");
    assert_eq!(clashes.len(), 1, "{clashes:?}");
    assert!(clashes[0].contains("lock.txt"), "{clashes:?}");
}

#[test]
fn a_failing_rebuild_command_falls_back_to_the_clash_handling_and_says_why() {
    let settings = "version = 1\n\n[tasks]\ngenerated_paths = \"lock.txt\"\ngenerated_command = \"echo REBUILD-BOOM; exit 4\"\n";
    let fixture = generated_clash(settings, &[]);
    let before = git_in(&fixture.repo, &["rev-parse", "shprd/r1/A"]);
    let worker = update_worker(&fixture, &[]);
    let _ = worker.tick();
    let clashes = gate_findings(&fixture, "integrate");
    assert_eq!(clashes.len(), 1, "{clashes:?}");
    assert!(clashes[0].contains("rebuilding them failed"), "{clashes:?}");
    assert!(clashes[0].contains("REBUILD-BOOM"), "{clashes:?}");
    assert_eq!(git_in(&fixture.repo, &["rev-parse", "shprd/r1/A"]), before);
    assert!(
        git_in(&fixture.home.join("wt-A"), &["status", "--porcelain"]).is_empty(),
        "the worktree is clean again"
    );
}

#[test]
fn failing_checks_on_a_rebuilt_clash_fall_back_to_the_clash_handling_and_say_why() {
    let fixture = generated_clash(GENERATED, &[]);
    let before = git_in(&fixture.repo, &["rev-parse", "shprd/r1/A"]);
    let worker = update_worker(&fixture, &["echo CHECK-BOOM; exit 1"]);
    let _ = worker.tick();
    let clashes = gate_findings(&fixture, "integrate");
    assert_eq!(clashes.len(), 1, "{clashes:?}");
    assert!(clashes[0].contains("the checks failed"), "{clashes:?}");
    assert!(clashes[0].contains("CHECK-BOOM"), "{clashes:?}");
    assert_eq!(git_in(&fixture.repo, &["rev-parse", "shprd/r1/A"]), before);
}

/// Like [`ready_repo`], but each task is still being worked on: spawned, with
/// a commit on its branch, and nothing handed in.
fn running_repo(tasks: &[(&str, &str, &str)]) -> Fixture {
    let fixture = ready_repo(&[]);
    for (id, file, body) in tasks {
        let tree = fixture.home.join(format!("wt-{id}"));
        let branch = format!("shprd/r1/{id}");
        git_in(
            &fixture.repo,
            &[
                "worktree",
                "add",
                "-b",
                &branch,
                &tree.display().to_string(),
                "main",
            ],
        );
        std::fs::write(tree.join(file), body).expect("work");
        git_in(&tree, &["add", "."]);
        git_in(&tree, &["commit", "-m", &format!("work of {id}")]);
        let seq = fixture.events().len() as u64 + 1;
        for event in ready_task(seq, id, "unused", &tree.display().to_string(), &branch, 1)
            .into_iter()
            .take(2)
        {
            append(&fixture, event.actor, event.kind);
        }
    }
    fixture
}

/// A pass worker over `fixture` whose live sessions are `nudges`.
fn warning_worker(fixture: &Fixture) -> (Worker, Arc<Mutex<Vec<String>>>) {
    let source = ScriptedFallback::default();
    let nudges = Arc::clone(&source.nudges);
    let mut worker = update_worker(fixture, &[]);
    worker.fallback = Some(Arc::new(source));
    (worker, nudges)
}

fn clash_warnings(fixture: &Fixture, task: &str) -> usize {
    fixture
        .events()
        .iter()
        .filter(
            |event| matches!(&event.kind, EventKind::BaseClashWarned { task: t, .. } if t == task),
        )
        .count()
}

#[test]
fn a_running_task_that_now_clashes_is_warned_once_and_a_clean_one_is_not() {
    let fixture = running_repo(&[("A", "shared.txt", "mine\n"), ("B", "b.txt", "b\n")]);
    main_moves(&fixture, "shared.txt", "theirs\n");
    let (worker, nudges) = warning_worker(&fixture);
    let _ = worker.tick();
    let _ = worker.tick();
    let sent = nudges.lock().unwrap().clone();
    let mine: Vec<&String> = sent.iter().filter(|text| text.starts_with("A/")).collect();
    assert_eq!(mine.len(), 1, "A is warned once: {sent:?}");
    assert!(mine[0].contains("shared.txt"), "{mine:?}");
    assert!(mine[0].contains("main moves"), "{mine:?}");
    assert!(mine[0].contains("merge main"), "{mine:?}");
    assert!(
        sent.iter().all(|text| !text.starts_with("B/")),
        "B merges cleanly and is left alone: {sent:?}"
    );
    assert_eq!(clash_warnings(&fixture, "A"), 1);
    assert_eq!(clash_warnings(&fixture, "B"), 0);
    // A later landing is a new warning for the same task.
    main_moves(&fixture, "shared.txt", "theirs again\n");
    let _ = worker.tick();
    assert_eq!(clash_warnings(&fixture, "A"), 2);
}

#[test]
fn a_task_that_already_reported_is_not_warned() {
    let fixture = ready_repo(&[("A", "shared.txt", "mine\n")]);
    main_moves(&fixture, "shared.txt", "theirs\n");
    let (worker, nudges) = warning_worker(&fixture);
    let _ = worker.tick();
    assert!(
        nudges.lock().unwrap().is_empty(),
        "{:?}",
        nudges.lock().unwrap()
    );
    assert_eq!(clash_warnings(&fixture, "A"), 0);
}

#[test]
fn a_clash_sent_back_is_resolved_by_a_worker_and_only_the_resolution_is_reviewed() {
    let fixture = ready_repo(&[("A", "shared.txt", "mine\n")]);
    main_moves(&fixture, "shared.txt", "theirs\n");
    fixture
        .settings("version = 1\n\n[roles.reviewer]\nagent = \"codex\"\nmodel = \"gpt-5-codex\"\n");
    let (review, calls) = reviewer_calls();
    let mut worker = update_worker(&fixture, &[]);
    worker.review = Some(review);
    // Pass 1 finds the clash and records it; pass 2 sends the task back.
    let _ = worker.tick().expect("the pass ran");
    assert_eq!(gate_findings(&fixture, "integrate").len(), 1);
    let next = worker.tick().expect("the next pass ran");
    assert!(
        next.steps
            .iter()
            .any(|step| step.action == "send_back" && step.task == "A" && step.ok),
        "A is sent back on its own: {next:?}"
    );
    assert!(
        fixture.state().asks.values().all(|ask| ask.task != "A"),
        "no card for the person"
    );
    // The worker of attempt 2 merges the base and resolves only the clash.
    let tree = fixture.home.join("wt-A");
    let _ = std::process::Command::new("git")
        .args(["merge", "--no-edit", "main"])
        .current_dir(&tree)
        .env("GIT_AUTHOR_NAME", "shprd tests")
        .env("GIT_AUTHOR_EMAIL", "tests@example.invalid")
        .env("GIT_COMMITTER_NAME", "shprd tests")
        .env("GIT_COMMITTER_EMAIL", "tests@example.invalid")
        .output();
    std::fs::write(tree.join("shared.txt"), "mine and theirs\n").expect("resolve");
    git_in(&tree, &["add", "."]);
    git_in(&tree, &["commit", "-m", "Merge main, resolve the clash"]);
    if !fixture.events().iter().any(
        |event| matches!(&event.kind, EventKind::Spawned { task, attempt: 2, .. } if task == "A"),
    ) {
        append(
            &fixture,
            Actor::Engine,
            EventKind::Spawned {
                task: String::from("A"),
                attempt: 2,
                agent: String::from("claude"),
                model: None,
                worktree: tree.display().to_string(),
                branch: String::from("shprd/r1/A"),
            },
        );
    }
    let reported = handed_in_attempt(fixture.events().len() as u64 + 1, 2).remove(1);
    append(&fixture, reported.actor, reported.kind);
    // The follow-up review runs on the resolved head; the resolution is never
    // carried over unreviewed (its packet is the resolution delta, covered in
    // the review command's own tests).
    let report = worker.tick().expect("the pass ran");
    assert!(report.ok(), "{:?}", report.steps);
    assert_eq!(*calls.lock().expect("calls"), vec![String::from("A")]);
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(event.kind, EventKind::ReviewCarriedOver { .. })),
        "the resolution is reviewed, not carried over"
    );
    // The review command (its own tests cover the packet: only the resolution
    // delta) records the request on the resolved head of attempt 2.
    let resolved = git_in(&tree, &["rev-parse", "HEAD"]);
    append(
        &fixture,
        Actor::Engine,
        EventKind::ReviewRequested {
            task: String::from("A"),
            attempt: 2,
            reviewer: String::from("codex"),
            degraded: false,
            note: None,
            head: Some(resolved.trim().to_string()),
        },
    );
    let state = fixture.state();
    let attempt = state.tasks["A"].latest_attempt().expect("attempt");
    assert_eq!(attempt.n, 2);
    let request = attempt.reviews.last().cloned().expect("the request");
    // The reviewer passes the resolution; the task then lands on main.
    append(
        &fixture,
        Actor::Engine,
        EventKind::GatePassed {
            task: String::from("A"),
            attempt: 2,
            gate: String::from("review"),
            findings: Vec::new(),
            source: Some(ReviewSource {
                reviewer: request.reviewer.clone(),
                findings_sha256: shprd_core::hash::sha256_hex(b"[]"),
                request_seq: request.seq,
            }),
        },
    );
    tick_until_landed(&fixture, &worker, &["A"], 8);
    assert_eq!(
        fixture.state().tasks["A"].status,
        shprd_core::state::TaskStatus::Integrated,
        "{:?}",
        fixture.events().iter().map(|e| &e.kind).collect::<Vec<_>>()
    );
    assert_eq!(
        std::fs::read_to_string(fixture.repo.join("shared.txt")).expect("landed"),
        "mine and theirs\n"
    );
}

/// `ready_repo` with a remote, where the integration branch (the base a task
/// lands on) moves on by one commit writing `file`, and `main` stays put.
fn ready_repo_with_remote(
    tasks: &[(&str, &str, &str)],
    file: &str,
    body: &str,
) -> (Fixture, TempDir) {
    let fixture = ready_repo(tasks);
    let remote = add_remote(&fixture.repo);
    main_moves(&fixture, file, body);
    git_in(&fixture.repo, &["branch", "-f", "integration/m8", "main"]);
    git_in(&fixture.repo, &["reset", "--hard", "HEAD~1"]);
    git_in(&fixture.repo, &["push", "origin", "main"]);
    (fixture, remote)
}

#[test]
fn with_a_remote_a_task_behind_the_integration_branch_is_updated_checked_and_landed() {
    let (fixture, _remote) =
        ready_repo_with_remote(&[("A", "a.txt", "a\n")], "other.txt", "landed meanwhile\n");
    let worker = update_worker(&fixture, &["test -f other.txt && test -f a.txt"]);
    tick_until_landed(&fixture, &worker, &["A"], 6);
    assert_eq!(
        fixture.state().tasks["A"].status,
        shprd_core::state::TaskStatus::Integrated,
        "{:?}",
        fixture.events().iter().map(|e| &e.kind).collect::<Vec<_>>()
    );
    assert!(gate_findings(&fixture, "integrate").is_empty());
    assert!(gate_findings(&fixture, "ci").is_empty());
    assert!(fixture.state().escalations.is_empty());
    for file in ["a.txt", "other.txt"] {
        git_in(
            &fixture.repo,
            &["cat-file", "-e", &format!("integration/m8:{file}")],
        );
    }
}

#[test]
fn with_a_remote_an_update_whose_checks_fail_sends_the_task_back_with_the_output() {
    let (fixture, _remote) =
        ready_repo_with_remote(&[("A", "a.txt", "a\n")], "other.txt", "landed meanwhile\n");
    let worker = update_worker(&fixture, &["echo boom-after-merge >&2; exit 1"]);
    let _ = worker.tick();
    let failed = gate_findings(&fixture, "ci");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].contains("boom-after-merge"), "{failed:?}");
    assert_ne!(
        fixture.state().tasks["A"].status,
        shprd_core::state::TaskStatus::Integrated
    );
}

#[test]
fn with_a_remote_a_clash_with_the_integration_branch_is_sent_back_with_the_files() {
    let (fixture, _remote) =
        ready_repo_with_remote(&[("A", "shared.txt", "mine\n")], "shared.txt", "theirs\n");
    let before = git_in(&fixture.repo, &["rev-parse", "shprd/r1/A"]);
    let worker = update_worker(&fixture, &[]);
    let _ = worker.tick();
    let clashes = gate_findings(&fixture, "integrate");
    assert_eq!(clashes.len(), 1, "{clashes:?}");
    assert!(clashes[0].contains("shared.txt"), "{clashes:?}");
    assert_eq!(git_in(&fixture.repo, &["rev-parse", "shprd/r1/A"]), before);
    assert!(fixture.state().asks.values().all(|ask| ask.task != "A"));
}

#[test]
fn three_accepted_tasks_land_in_a_row_each_on_top_of_the_one_before() {
    let fixture = ready_repo(&[
        ("A", "a.txt", "a\n"),
        ("B", "b.txt", "b\n"),
        ("C", "c.txt", "c\n"),
    ]);
    main_moves(&fixture, "other.txt", "landed meanwhile\n");
    let worker = update_worker(&fixture, &["test -f other.txt"]);
    tick_until_landed(&fixture, &worker, &["A", "B", "C"], 20);
    let state = fixture.state();
    for id in ["A", "B", "C"] {
        assert_eq!(
            state.tasks[id].status,
            shprd_core::state::TaskStatus::Integrated,
            "{id}: {:?}",
            fixture.events().iter().map(|e| &e.kind).collect::<Vec<_>>()
        );
    }
    assert!(gate_findings(&fixture, "integrate").is_empty());
    assert!(gate_findings(&fixture, "ci").is_empty());
    assert!(state.escalations.is_empty(), "{:?}", state.escalations);
    for file in ["a.txt", "b.txt", "c.txt", "other.txt"] {
        assert!(fixture.repo.join(file).exists(), "{file} landed on main");
    }
}

#[test]
fn an_update_whose_checks_run_out_of_disk_is_retried_not_sent_back() {
    let fixture = ready_repo(&[("A", "a.txt", "a\n")]);
    main_moves(&fixture, "other.txt", "landed meanwhile\n");
    let flag = fixture.repo.join("space-is-back");
    let check = format!(
        "test -f {} || {{ echo 'error: No space left on device (os error 28)' >&2; exit 1; }}",
        flag.display()
    );
    let worker = update_worker(&fixture, &[check.as_str()]);
    let _ = worker.tick();
    assert!(
        gate_findings(&fixture, "ci").is_empty(),
        "a full disk is not a code failure"
    );
    assert_ne!(
        fixture.state().tasks["A"].status,
        shprd_core::state::TaskStatus::Integrated
    );
    std::fs::write(&flag, "ok").expect("space returns");
    tick_until_landed(&fixture, &worker, &["A"], 6);
    assert_eq!(
        fixture.state().tasks["A"].status,
        shprd_core::state::TaskStatus::Integrated,
        "the update and its checks ran again once there was room"
    );
    assert!(gate_findings(&fixture, "ci").is_empty());
}

#[test]
fn an_update_waits_while_the_disk_is_below_the_floor_and_runs_when_space_returns() {
    let fixture = ready_repo(&[("A", "a.txt", "a\n")]);
    main_moves(&fixture, "other.txt", "landed meanwhile\n");
    let marker = fixture.repo.join("check-ran");
    let check = format!("touch {}", marker.display());
    let mut worker = update_worker(&fixture, &[check.as_str()]);
    let free = Arc::new(std::sync::atomic::AtomicU64::new(1024 * 1024 * 1024));
    let reader_free = Arc::clone(&free);
    worker.free_space = Some(Arc::new(move |_| {
        Some(reader_free.load(std::sync::atomic::Ordering::SeqCst))
    }));
    for _ in 0..3 {
        let _ = worker.tick();
    }
    assert!(!marker.exists(), "no re-check runs on a nearly full disk");
    free.store(
        100 * 1024 * 1024 * 1024,
        std::sync::atomic::Ordering::SeqCst,
    );
    tick_until_landed(&fixture, &worker, &["A"], 6);
    assert!(
        marker.exists(),
        "the re-check ran by itself once space was back"
    );
}

/// A task added at `seq` that waits on `dep`.
fn added_after(seq: u64, id: &str, dep: &str) -> Event {
    let mut event = added(seq, id);
    if let EventKind::TaskAdded { deps, .. } = &mut event.kind {
        deps.push(dep.to_string());
    }
    event
}

#[test]
fn a_pass_starts_the_tasks_whose_dep_landed_and_the_ones_added_since() {
    // SHP-69: after a task landed, its dependents and a task added while the
    // service runs start on the service's next pass, with a slot free.
    let mut log = vec![started()];
    log.extend(ready_task(2, "A", "abc", "/wt/A", "shprd/r1/A", 1));
    log.push(ev(
        8,
        EventKind::Integrated {
            task: String::from("A"),
            commits: Vec::new(),
        },
    ));
    log.push(added_after(9, "B", "A"));
    log.push(added_after(10, "C", "A"));
    let fixture = Fixture::new(log);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let worker = fixture.worker(
        Arc::new(MuxFacts {
            mux: Arc::new(shprd_mux::fake::FakeMux::default()),
            prs: BTreeMap::new(),
        }),
        Arc::new(SharedFake::new(vec![])),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::clone(&calls)),
    );
    worker.tick().expect("the pass ran");
    let started_now = calls.lock().expect("lock").clone();
    assert_eq!(started_now, vec!["B", "C"], "dependents start");

    // A task added while the service runs starts on the pass after.
    append(
        &fixture,
        Actor::Engine,
        EventKind::TaskAdded {
            task: String::from("D"),
            title: String::from("task D"),
            scope: Vec::new(),
            acceptance: vec![String::from("it works")],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        },
    );
    worker.tick().expect("the second pass ran");
    assert!(
        calls.lock().expect("lock").contains(&String::from("D")),
        "{:?}",
        calls.lock().expect("lock")
    );
}

/// A coordinator pane that keeps every line it is told.
#[derive(Default)]
struct Told {
    lines: Mutex<Vec<String>>,
}

impl shprd_server::Coordinator for Told {
    fn pane(&self, _: &RunState) -> Option<String> {
        Some(String::from("pane-1"))
    }

    fn tell(&self, _: &str, text: &str) -> Result<(), String> {
        self.lines.lock().expect("lines").push(text.to_string());
        Ok(())
    }
}

/// A run where `T1` is working on a branch that changed `calc/ops.py`, `T4`
/// (scope `calc/ops.py`) and `T5` (scope `docs`) are queued, and the person
/// holds the overlap threshold at one file.
fn overlap_fixture(extra: Vec<Event>) -> Fixture {
    let mut log = vec![
        started(),
        added_scoped(2, "T1", "calc"),
        spawned_ev(3, "T1"),
        added_scoped(4, "T4", "calc/ops.py"),
        added_scoped(5, "T5", "docs"),
    ];
    log.extend(extra);
    let fixture = Fixture::new(log);
    fixture.settings("version = 1\n\n[tasks]\noverlap_files = 1\n");
    let repo = &fixture.repo;
    git_in(repo, &["checkout", "-q", "shprd/r1/T1"]);
    std::fs::create_dir_all(repo.join("calc")).expect("mkdir");
    std::fs::write(repo.join("calc").join("ops.py"), "x = 1\n").expect("write");
    git_in(repo, &["add", "calc"]);
    git_in(repo, &["commit", "-m", "shprd test: T1 edits ops.py"]);
    git_in(repo, &["checkout", "-q", "main"]);
    fixture
}

/// One pass of `fixture` with a coordinator that keeps what it is told.
fn overlap_pass(
    fixture: &Fixture,
    calls: &Arc<Mutex<Vec<String>>>,
    told: &Arc<Told>,
) -> shprd_server::tick::TickReport {
    let mut worker = fixture.worker(
        Arc::new(Scripted {
            live: BTreeSet::from([String::from("T1")]),
            ..Scripted::default()
        }),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::clone(calls)),
    );
    worker.news = Some(shprd_server::NewsDesk {
        coordinator: Arc::clone(told) as Arc<dyn shprd_server::Coordinator>,
        settle_ms: 0,
        clock: Arc::new(SystemClock) as Arc<dyn Clock + Send + Sync>,
    });
    worker.tick().expect("the pass ran")
}

#[test]
fn a_task_sharing_files_with_a_running_task_waits_and_the_coordinator_is_told_once() {
    let fixture = overlap_fixture(Vec::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::new(Told::default());
    overlap_pass(&fixture, &calls, &told);
    // T4 shares `calc/ops.py` with T1 and waits; T5 shares nothing and starts.
    assert_eq!(*calls.lock().expect("calls"), ["T5"]);
    overlap_pass(&fixture, &calls, &told);
    let lines = told.lines.lock().expect("lines");
    let held: Vec<_> = lines
        .iter()
        .filter(|line| line.contains("T4 waits for T1"))
        .collect();
    assert_eq!(held.len(), 1, "one line, however many passes: {lines:?}");
    assert!(held[0].contains("calc/ops.py"), "{held:?}");
    assert!(
        !calls.lock().expect("calls").contains(&String::from("T4")),
        "T4 never started"
    );
}

#[test]
fn a_task_sharing_nothing_with_a_running_task_starts_as_before() {
    let fixture = overlap_fixture(Vec::new());
    // Raise the bar above what T4 shares: nothing is held.
    fixture.settings("version = 1\n\n[tasks]\noverlap_files = 2\n");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::new(Told::default());
    overlap_pass(&fixture, &calls, &told);
    let mut started = calls.lock().expect("calls").clone();
    started.sort();
    assert_eq!(started, ["T4", "T5"]);
    assert!(
        told.lines
            .lock()
            .expect("lines")
            .iter()
            .all(|line| !line.contains("waits for")),
        "no hold, no line"
    );
}

#[test]
fn a_held_task_does_not_wait_on_a_dropped_task() {
    let fixture = overlap_fixture(vec![ev(
        6,
        EventKind::TaskDropped {
            task: String::from("T1"),
            reason: String::from("shprd test: dropped"),
        },
    )]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::new(Told::default());
    overlap_pass(&fixture, &calls, &told);
    assert!(
        calls.lock().expect("calls").contains(&String::from("T4")),
        "T4 starts: the task it shared files with is gone"
    );
}

#[test]
fn a_held_task_waits_on_a_running_task_that_reads_as_needs_you() {
    // T1's agent is live but blocked on an open ask: it is still running, so T4 waits.
    let fixture = overlap_fixture(vec![ev(
        6,
        EventKind::AskRaised {
            task: String::from("T1"),
            ask: String::from("a1"),
            ask_kind: shprd_core::ask::AskKind::Permission,
            text: String::from("shprd test: run cargo test"),
            options: vec![String::from("Allow"), String::from("Deny")],
            created_at_ms: 1,
            expires_at_ms: None,
        },
    )]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::new(Told::default());
    overlap_pass(&fixture, &calls, &told);
    assert!(!calls.lock().expect("calls").contains(&String::from("T4")));
}

#[test]
fn a_held_task_does_not_wait_on_a_stalled_task() {
    // T1's agent has sat idle for longer than the quiet limit: it will not land
    // soon, so nothing waits on it.
    struct Quiet;
    impl FactsSource for Quiet {
        fn pr(&self, _: &shprd_core::state::Task, _: &RunState) -> Option<PrFacts> {
            None
        }
        fn live(&self, _: &RunState) -> BTreeSet<String> {
            BTreeSet::from([String::from("T1")])
        }
        fn reading(&self, _: &RunState, _: u64) -> Option<tick::HostReading> {
            Some(tick::HostReading {
                live: BTreeSet::from([String::from("T1")]),
                idle: BTreeMap::from([(String::from("T1"), 1)]),
                ..tick::HostReading::default()
            })
        }
    }
    let fixture = overlap_fixture(Vec::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let worker = fixture.worker(
        Arc::new(Quiet),
        Arc::new(NoForge),
        config(shprd_core::config::MergePolicy::Auto),
        recording_start(Arc::clone(&calls)),
    );
    worker.tick().expect("the pass ran");
    assert!(calls.lock().expect("calls").contains(&String::from("T4")));
}

#[test]
fn the_hold_is_the_ticks_alone_so_a_start_from_the_row_goes_ahead() {
    // The row's Start goes through the starter, not the planner: the hold only
    // stops the tick's own start.
    let fixture = overlap_fixture(Vec::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::new(Told::default());
    overlap_pass(&fixture, &calls, &told);
    assert!(!calls.lock().expect("calls").contains(&String::from("T4")));
    let start = recording_start(Arc::clone(&calls));
    start(&fixture.repo, "T4").expect("the person's start goes ahead");
    assert!(calls.lock().expect("calls").contains(&String::from("T4")));
}
