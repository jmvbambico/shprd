//! End-to-end tests for `shprd land`: one task's own pull request, and the
//! run-level pull request the integration branch used to land from. They drive
//! the real binary against a throwaway repository whose `origin` is a local bare
//! repository, with a scripted forge standing in for `gh` through
//! `SHPRD_FAKE_FORGE`.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use shprd_core::event::{Actor, Event, EventKind};
use tempfile::TempDir;

mod support;

use support::isolate;

/// The binary under test, built by cargo for this integration test.
const BIN: &str = env!("CARGO_BIN_EXE_shprd");

/// The environment variable that points `land` at a scripted forge.
const FAKE_FORGE: &str = "SHPRD_FAKE_FORGE";

/// The environment variable that names the actor.
///
/// These tests exercise the human path, so a worker's own `SHPRD_ACTOR` must
/// not leak into the binary and make it think a human is an agent. A test that
/// wants an agent actor sets it explicitly on its own command.
const ACTOR_ENV: &str = "SHPRD_ACTOR";

/// The branch the run pushes.
const INT_BRANCH: &str = "shprd/r1/int";

/// The integration branch a run with its own branch pushes.
const SEPARATE_BRANCH: &str = "integration/r1";

/// A repository, a bare `origin`, a home, and the temp directory holding them.
struct Fixture {
    /// Keeps the temp directory alive.
    _temp: TempDir,
    /// The repository the run works on.
    root: PathBuf,
    /// The home whose `.shprd` holds worktrees and locks.
    home: PathBuf,
    /// The bare repository that stands in for the remote.
    origin: PathBuf,
}

/// Creates a directory, panicking on failure.
fn mkdir(path: &Path) {
    if let Err(err) = std::fs::create_dir_all(path) {
        panic!("mkdir {}: {err}", path.display());
    }
}

/// Writes a file, panicking on failure.
fn write(path: &Path, body: &str) {
    if let Err(err) = std::fs::write(path, body) {
        panic!("write {}: {err}", path.display());
    }
}

impl Fixture {
    /// The folder this repository's review packets live under, keyed as the
    /// binary keys it.
    fn reviews(&self) -> PathBuf {
        shprd_git::worktree::Layout::from_settings(&self.home, &self.root).reviews_root()
    }
    /// A repository on `main` with a seed commit, and an empty bare origin.
    fn new() -> Fixture {
        let temp = match TempDir::new() {
            Ok(temp) => temp,
            Err(err) => panic!("tempdir: {err}"),
        };
        let root = temp.path().join("repo");
        let home = temp.path().join("home");
        let origin = temp.path().join("origin.git");
        mkdir(&root);
        mkdir(&home);
        let fixture = Fixture {
            _temp: temp,
            root,
            home,
            origin,
        };
        fixture.git(&[
            "init",
            "--bare",
            fixture.origin.to_str().unwrap_or("origin.git"),
        ]);
        fixture.git(&["init", "-b", "main"]);
        fixture.git(&["config", "user.name", "shprd tests"]);
        fixture.git(&["config", "user.email", "tests@example.invalid"]);
        fixture.git(&["config", "commit.gpgsign", "false"]);
        fixture.git(&[
            "remote",
            "add",
            "origin",
            fixture.origin.to_str().unwrap_or("origin.git"),
        ]);
        write(&fixture.root.join("a.txt"), "one\n");
        fixture.git(&["add", "--", "a.txt"]);
        fixture.git(&["commit", "-m", "seed"]);
        fixture.write_config("ask", None);
        fixture
    }

    /// Runs git in the repository, asserting success, and returns its stdout.
    fn git(&self, args: &[&str]) -> String {
        let output = match Command::new("git")
            .args(args)
            .current_dir(&self.root)
            .output()
        {
            Ok(output) => output,
            Err(err) => panic!("git {args:?}: {err}"),
        };
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Writes `.shprd/config.toml` with the givens.
    fn write_config(&self, merge: &str, integration: Option<&str>) {
        let dir = self.root.join(".shprd");
        mkdir(&dir);
        let gate = integration.unwrap_or("true");
        let body = format!("[gates]\nworker = [\"true\"]\nintegration = [\"{gate}\"]");
        write(&dir.join("config.toml"), &body);
        {
            let dir = self.home.join(".config").join("shprd");
            mkdir(&dir);
            write(
                &dir.join("settings.toml"),
                &format!(
                    "version = 1

[tasks]
merge = \"{merge}\"
"
                ),
            );
        }
    }

    /// The scripted forge's file.
    fn forge_script(&self) -> PathBuf {
        self.home.join("forge.json")
    }

    /// Scripts the forge: `open`/`status` JSON, written before each call.
    fn script_forge(&self, script: &str) {
        write(&self.forge_script(), script);
    }

    /// Everything the scripted forge was asked by the most recent run, one call
    /// per line: each process starts from its script and rewrites the journal.
    fn forge_calls(&self) -> Vec<String> {
        let path = PathBuf::from(format!("{}.calls", self.forge_script().display()));
        match std::fs::read_to_string(&path) {
            Ok(text) => text.lines().map(str::to_string).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// One command against this fixture, with the scripted forge in place.
    fn command(&self, args: &[&str]) -> Command {
        let mut all: Vec<String> = vec![
            "--repo".to_string(),
            self.root.display().to_string(),
            "--home".to_string(),
            self.home.display().to_string(),
            "--no-dagr".to_string(),
        ];
        all.extend(args.iter().map(|arg| (*arg).to_string()));
        let mut command = Command::new(BIN);
        isolate(&mut command, &self.home);
        command
            .args(&all)
            .env(FAKE_FORGE, self.forge_script().display().to_string())
            .env_remove(ACTOR_ENV);
        command
    }

    /// Runs the binary against this fixture.
    fn run(&self, args: &[&str]) -> Output {
        if !self.forge_script().exists() {
            self.script_forge("{}");
        }
        match self.command(args).output() {
            Ok(output) => output,
            Err(err) => panic!("running {BIN}: {err}"),
        }
    }

    /// Runs the binary and asserts it succeeded, returning stdout.
    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{args:?} failed ({:?}): {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    /// Runs the binary and asserts it was refused with exit 2.
    fn refused(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?} should have been refused, stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        String::from_utf8_lossy(&output.stderr).to_string()
    }

    /// Starts run `r1`, cut from `main`, integrating on `main`.
    fn start(&self) {
        self.start_run("r1");
    }

    /// Starts run `id` on `main`, after letting the checkout go of it.
    fn start_run(&self, id: &str) {
        // The run lands on `main`, which git lets one worktree hold: the
        // checkout lets go of it first, as `run start` asks of a person.
        self.git(&["switch", "--detach"]);
        self.ok(&[
            "run",
            "start",
            "--run-id",
            id,
            "--base",
            "main",
            "--integration",
            "main",
        ]);
    }

    /// Starts run `r1` cut from `main`, integrating on its own branch.
    fn start_separate(&self) {
        self.git(&["push", "origin", "main"]);
        self.git(&["switch", "--detach"]);
        self.ok(&[
            "run",
            "start",
            "--run-id",
            "r1",
            "--base",
            "main",
            "--integration",
            SEPARATE_BRANCH,
        ]);
    }

    /// Adds task `id` and leaves it working: spawned, never reported.
    fn working_task(&self, id: &str) {
        self.ok(&[
            "agent",
            "task",
            "add",
            "--id",
            id,
            "--title",
            "a task",
            "--scope",
            "a.txt",
            "--acceptance",
            "it works",
        ]);
        self.ok(&[
            "agent",
            "spawn",
            "--record-only",
            "--task",
            id,
            "--attempt",
            "1",
            "--agent",
            "w1",
            "--worktree",
            "/tmp/wt",
            "--branch",
            "feature/t1",
        ]);
    }

    /// Appends a recorded review dispatch to the run log.
    ///
    /// `shprd agent review` opens a reviewer tab in a multiplexer, which no
    /// test here has, so the fact it would record is written directly.
    fn review_requested(&self, id: &str, reviewer: &str, degraded: bool) {
        let path = self.root.join(".shprd").join("events.jsonl");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => panic!("read {}: {err}", path.display()),
        };
        let seq = text.lines().count() as u64 + 1;
        let event = Event {
            seq,
            at_ms: 1_700_000_000_000 + seq,
            actor: Actor::Human,
            kind: EventKind::ReviewRequested {
                task: id.to_string(),
                attempt: 1,
                reviewer: reviewer.to_string(),
                degraded,
                note: None,
                head: None,
            },
        };
        let line = match serde_json::to_string(&event) {
            Ok(line) => line,
            Err(err) => panic!("serialize the review request: {err}"),
        };
        write(&path, &format!("{text}{line}\n"));
    }

    /// Drives task `id` from added to passed, with an independent review.
    fn passed_task(&self, id: &str) {
        self.passed_task_with(id, false);
    }

    /// Drives task `id` from added to passed, with a review that is degraded or
    /// not, and a passing `review` gate.
    fn passed_task_with(&self, id: &str, degraded: bool) {
        self.ok(&[
            "agent",
            "task",
            "add",
            "--id",
            id,
            "--title",
            "a task",
            "--scope",
            "a.txt",
            "--acceptance",
            "it works",
        ]);
        self.ok(&[
            "agent",
            "spawn",
            "--record-only",
            "--task",
            id,
            "--attempt",
            "1",
            "--agent",
            "w1",
            "--worktree",
            "/tmp/wt",
            "--branch",
            "feature/t1",
        ]);
        self.ok(&[
            "agent",
            "report",
            "--check",
            "tests|cargo test|0",
            "--task",
            id,
            "--attempt",
            "1",
            "--status",
            "completed",
            "--summary",
            "done",
            "--changed",
            "a.txt",
        ]);
        self.review_requested(id, "c1", degraded);
        self.ok(&[
            "agent",
            "gate",
            "pass",
            "--task",
            id,
            "--attempt",
            "1",
            "--gate",
            "lint",
        ]);
        // The reviewer writes its packet; the engine decides from it.
        let packet = self.reviews().join("r1").join(format!("{id}-a1"));
        if let Err(err) = std::fs::create_dir_all(&packet) {
            panic!("mkdir {}: {err}", packet.display());
        }
        write(&packet.join("findings.json"), "[]");
        self.ok(&[
            "--as",
            "engine",
            "agent",
            "review-verdict",
            "--task",
            id,
            "--attempt",
            "1",
        ]);
    }

    /// Commits one rewrite of `file` on `branch`, cut from `main`.
    fn commit_on(&self, branch: &str, file: &str, body: &str, message: &str) {
        self.git(&["checkout", "-b", branch, "main"]);
        write(&self.root.join(file), body);
        self.git(&["add", "--", file]);
        self.git(&["commit", "-m", message]);
        self.git(&["checkout", "main"]);
    }

    /// Passes `id`, lands its branch, then runs the full gate.
    fn land_a_task(&self, id: &str) {
        self.land_a_task_with(id, false);
    }

    /// Lands `id` after a review that is degraded or not.
    fn land_a_task_with(&self, id: &str, degraded: bool) {
        self.passed_task_with(id, degraded);
        self.commit_on("feature/t1", "a.txt", "feature\n", "the task's work");
        self.ok(&["agent", "integrate", "--task", id]);
        self.ok(&["gate"]);
    }

    /// The integration worktree the run owns.
    fn integration(&self) -> PathBuf {
        shprd_git::worktree::Layout::default_for_home(&self.home).path("repo", "r1", "_int")
    }

    /// The integration worktree's head.
    fn integration_head(&self) -> String {
        self.git_in(&self.integration(), &["rev-parse", "HEAD"])
    }

    /// Runs git in `dir`, asserting success, and returns its stdout.
    fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let output = match Command::new("git").args(args).current_dir(dir).output() {
            Ok(output) => output,
            Err(err) => panic!("git {args:?} in {}: {err}", dir.display()),
        };
        assert!(
            output.status.success(),
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// The bare origin's head for `branch`, or `None` when it is absent.
    fn origin_head(&self, branch: &str) -> Option<String> {
        let output = match Command::new("git")
            .args(["rev-parse", "--verify", &format!("refs/heads/{branch}")])
            .current_dir(&self.origin)
            .output()
        {
            Ok(output) => output,
            Err(err) => panic!("git rev-parse in the origin: {err}"),
        };
        if !output.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Every event in the log, oldest first.
    fn events(&self) -> Vec<Event> {
        let path = self.root.join(".shprd").join("events.jsonl");
        let body = match std::fs::read_to_string(&path) {
            Ok(body) => body,
            Err(err) => panic!("read {}: {err}", path.display()),
        };
        let mut events = Vec::new();
        for line in body.lines() {
            match serde_json::from_str::<Event>(line) {
                Ok(event) => events.push(event),
                Err(err) => panic!("bad event line {line:?}: {err}"),
            }
        }
        events
    }

    /// The pull request the log recorded opening, if any.
    fn opened_pr(&self) -> Option<(u64, String)> {
        for event in self.events().into_iter().rev() {
            if let EventKind::PrOpened { number, url, .. } = event.kind {
                return Some((number, url));
            }
        }
        None
    }

    /// The run's integration lock file, `<home>/.shprd/locks/repo-r1-int.lock`.
    ///
    /// The path is the one `lock_run` names; a unit test in `cmd/run_lock.rs`
    /// keeps that name honest, and a verb that stopped taking the lock would
    /// fail the waiting test below rather than pass it.
    fn lock_path(&self) -> PathBuf {
        shprd_git::integrate::lock_path_for(&self.layout(), "repo", "r1")
    }

    /// The layout the run's records are keyed by.
    fn layout(&self) -> shprd_git::worktree::Layout {
        shprd_git::worktree::Layout::from_settings(&self.home, &self.root)
    }

    /// Takes the run's integration lock, as a verb writing the worktree would.
    fn hold_lock(&self) -> std::fs::File {
        let path = self.lock_path();
        if let Some(dir) = path.parent() {
            mkdir(dir);
        }
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
        {
            Ok(file) => file,
            Err(err) => panic!("open {}: {err}", path.display()),
        };
        if let Err(err) = file.lock() {
            panic!("lock {}: {err}", path.display());
        }
        file
    }

    /// Starts the binary without waiting for it, so a test can watch it block.
    fn spawn(&self, args: &[&str]) -> Child {
        if !self.forge_script().exists() {
            self.script_forge("{}");
        }
        match self
            .command(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(err) => panic!("spawning {BIN} {args:?}: {err}"),
        }
    }

    /// The head the log's last approval named, if any.
    fn approved_head(&self) -> Option<String> {
        for event in self.events().into_iter().rev() {
            if let EventKind::Approved { head_sha, .. } = event.kind {
                return Some(head_sha);
            }
        }
        None
    }

    /// True when the log recorded a merge of `number`.
    fn recorded_merge(&self, number: u64) -> bool {
        self.events().iter().any(
            |event| matches!(&event.kind, EventKind::PrMerged { number: n, .. } if *n == number),
        )
    }

    /// Writes `[land]` with `merge`, protecting exactly `protected`.
    ///
    /// The per-task tests need `main` unprotected to exercise an automatic
    /// merge, which the default list protects on purpose.
    fn write_land_config(&self, merge: &str, protected: &[&str]) {
        let dir = self.root.join(".shprd");
        mkdir(&dir);
        let list = protected
            .iter()
            .map(|name| format!("\"{name}\""))
            .collect::<Vec<_>>()
            .join(", ");
        write(
            &dir.join("config.toml"),
            &format!("[gates]\nworker = [\"true\"]\n\n[land]\nprotected = [{list}]\n"),
        );
        {
            let dir = self.home.join(".config").join("shprd");
            mkdir(&dir);
            write(
                &dir.join("settings.toml"),
                &format!(
                    "version = 1

[tasks]
merge = \"{merge}\"
"
                ),
            );
        }
    }

    /// A real worktree for `task` on `branch`, cut from `main`.
    fn task_worktree(&self, task: &str, branch: &str) -> PathBuf {
        let layout = shprd_git::worktree::Layout::default_for_home(&self.home);
        match shprd_git::worktree::create(&self.root, &layout, "r1", task, "main") {
            Ok(worktree) => {
                assert_eq!(worktree.branch, branch, "the layout names the branch");
                worktree.path
            }
            Err(err) => panic!("creating the task's worktree: {err}"),
        }
    }

    /// A task that reported a commit, passed a gate and was reviewed
    /// independently, with its attempt working in `worktree` on `branch`.
    fn passed_task_in(&self, id: &str, worktree: &Path, branch: &str) {
        let path = worktree.display().to_string();
        let head = self.git_in(worktree, &["rev-parse", "HEAD"]);
        self.ok(&[
            "agent",
            "task",
            "add",
            "--id",
            id,
            "--title",
            "a task",
            "--scope",
            "a.txt",
            "--acceptance",
            "it works",
        ]);
        self.ok(&[
            "agent",
            "spawn",
            "--record-only",
            "--task",
            id,
            "--attempt",
            "1",
            "--agent",
            "w1",
            "--worktree",
            &path,
            "--branch",
            branch,
        ]);
        self.ok(&[
            "agent",
            "report",
            "--check",
            "tests|cargo test|0",
            "--task",
            id,
            "--attempt",
            "1",
            "--status",
            "completed",
            "--summary",
            "done",
            "--changed",
            "a.txt",
            "--commit",
            &head,
        ]);
        self.review_requested(id, "c1", false);
        self.ok(&[
            "agent",
            "gate",
            "pass",
            "--task",
            id,
            "--attempt",
            "1",
            "--gate",
            "lint",
        ]);
        let packet = self.reviews().join("r1").join(format!("{id}-a1"));
        if let Err(err) = std::fs::create_dir_all(&packet) {
            panic!("mkdir {}: {err}", packet.display());
        }
        write(&packet.join("findings.json"), "[]");
        self.ok(&[
            "--as",
            "engine",
            "agent",
            "review-verdict",
            "--task",
            id,
            "--attempt",
            "1",
        ]);
    }

    /// A task with work to land: its own worktree with one commit, reported and
    /// reviewed. Returns the worktree and its head.
    fn landable_task(&self, id: &str, branch: &str) -> (PathBuf, String) {
        let worktree = self.task_worktree(id, branch);
        write(&worktree.join("a.txt"), "the task's work\n");
        self.git_in(&worktree, &["add", "--", "a.txt"]);
        self.git_in(&worktree, &["commit", "-m", "the task's work"]);
        let head = self.git_in(&worktree, &["rev-parse", "HEAD"]);
        self.passed_task_in(id, &worktree, branch);
        (worktree, head)
    }

    /// The outcomes the log recorded for `task`, oldest first.
    fn landed_outcomes(&self, task: &str) -> Vec<EventKind> {
        self.events()
            .into_iter()
            .filter(
                |event| matches!(&event.kind, EventKind::TaskLanded { task: t, .. } if t == task),
            )
            .map(|event| event.kind)
            .collect()
    }
}

/// A forge script for one task's pull request: #1 at `head`, optionally already
/// open for `branch`.
fn task_script(branch: &str, head: &str, checks: Option<bool>, open: bool) -> String {
    let mut script = serde_json::json!({
        "status": [{
            "number": 1,
            "approved": false,
            "checks_passed": checks,
            "merged": false,
            "head_sha": head,
        }],
    });
    if open {
        script["open"] = serde_json::json!([{
            "number": 1,
            "url": "https://example.invalid/pull/1",
            "head": branch,
        }]);
    }
    script.to_string()
}

/// The two vars a per-task landing test starts from: a run cut from `main`,
/// a landable task on its own branch, and the config the policy needs.
fn landing_task_fixture(merge: &str) -> (Fixture, String) {
    let fixture = Fixture::new();
    fixture.write_land_config(merge, &[]);
    fixture.start();
    let (_, head) = fixture.landable_task("T1", "shprd/r1/T1");
    (fixture, head)
}

/// The calls the scripted forge recorded that start with `prefix`.
fn calls_with(calls: &[String], prefix: &str) -> Vec<String> {
    calls
        .iter()
        .filter(|call| call.starts_with(prefix))
        .cloned()
        .collect()
}

/// The body file of the last `create` or `edit_body` the scripted forge saw.
fn body_of(call: &str) -> PathBuf {
    let path = match call.rsplit_once(' ') {
        Some((_, path)) => path,
        None => panic!("a forge call with no body file: {call}"),
    };
    PathBuf::from(path)
}

/// A forge script whose pull request #1 has `status`.
fn status_script(head: &str, approved: bool, checks: Option<bool>) -> String {
    let script = serde_json::json!({
        "status": [{
            "number": 1,
            "url": "https://example.invalid/pull/1",
            "head": INT_BRANCH,
            "approved": approved,
            "checks_passed": checks,
            "merged": false,
            "head_sha": head,
        }],
    });
    script.to_string()
}

#[test]
fn every_precondition_refuses_and_writes_no_pull_request() {
    let fixture = Fixture::new();
    let message = fixture.refused(&["land"]);
    assert!(message.contains("no run yet"), "{message}");

    fixture.start();
    let message = fixture.refused(&["land"]);
    assert!(message.contains("no task is integrated"), "{message}");

    let busy = Fixture::new();
    busy.start();
    busy.working_task("T1");
    let message = busy.refused(&["land"]);
    assert!(message.contains("is Working"), "{message}");

    let ungated = Fixture::new();
    ungated.start();
    ungated.passed_task("T1");
    ungated.commit_on("feature/t1", "a.txt", "feature\n", "the task's work");
    ungated.ok(&["agent", "integrate", "--task", "T1"]);
    let message = ungated.refused(&["land"]);
    assert!(message.contains("no full gate has run"), "{message}");

    assert!(
        fixture.forge_calls().is_empty(),
        "a refused land asks the forge nothing"
    );
}

#[test]
fn a_stale_gate_is_refused_after_the_head_moves() {
    let fixture = Fixture::new();
    fixture.start();
    fixture.land_a_task("T1");
    // A commit after the gate moves the integration head past the one it ran on.
    let worktree = fixture.integration();
    fixture.git_in(
        &worktree,
        &["commit", "--allow-empty", "-m", "after the gate"],
    );
    fixture.script_forge("{}");
    let message = fixture.refused(&["land"]);
    assert!(message.contains("run `shprd gate` again"), "{message}");
    assert!(fixture.opened_pr().is_none(), "nothing was opened");
}

#[test]
fn a_release_target_different_from_the_base_is_where_the_pull_request_opens() {
    let fixture = Fixture::new();
    fixture.start();
    fixture.land_a_task("T1");
    fixture.script_forge("{}");
    let path = fixture
        .home
        .join(".config")
        .join("shprd")
        .join("settings.toml");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    write(&path, &format!("{text}release_target = \"release/2099\"\n"));
    fixture.ok(&["land"]);
    let calls = fixture.forge_calls();
    let created = calls_with(&calls, "create ");
    assert_eq!(created.len(), 1, "{calls:?}");
    assert!(
        created[0].starts_with("create release/2099 shprd/r1/int "),
        "{calls:?}"
    );
}

#[test]
fn a_full_run_pushes_the_branch_and_opens_one_pull_request() {
    let fixture = Fixture::new();
    fixture.start();
    fixture.land_a_task("T1");
    fixture.script_forge("{}");
    let head = fixture.integration_head();

    let printed = fixture.ok(&["land"]);
    assert!(
        printed.contains("https://example.invalid/pull/1"),
        "the url is printed: {printed}"
    );
    assert_eq!(
        fixture.origin_head(INT_BRANCH).as_deref(),
        Some(head.as_str()),
        "the branch reached the bare origin"
    );
    let calls = fixture.forge_calls();
    let created = calls_with(&calls, "create ");
    assert_eq!(created.len(), 1, "{calls:?}");
    assert!(
        created[0].starts_with("create main shprd/r1/int r1: a task "),
        "{calls:?}"
    );
    assert_eq!(
        calls_with(&calls, "edit_body ").len(),
        0,
        "nothing to edit yet: {calls:?}"
    );
    assert_eq!(
        fixture.opened_pr(),
        Some((1, "https://example.invalid/pull/1".to_string()))
    );

    // A second land refreshes the same pull request instead of opening another,
    // which is what the forge reports once the first one exists.
    fixture.script_forge(
        r#"{"open":[{"number":1,"url":"https://example.invalid/pull/1","head":"shprd/r1/int"}]}"#,
    );
    fixture.ok(&["land"]);
    let calls = fixture.forge_calls();
    assert_eq!(
        calls_with(&calls, "create ").len(),
        0,
        "the second land must not open a second pull request: {calls:?}"
    );
    let edits = calls_with(&calls, "edit_body ");
    assert_eq!(edits.len(), 1, "{calls:?}");
    assert!(edits[0].starts_with("edit_body 1 "), "{calls:?}");
    let events = fixture.events();
    let opens = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::PrOpened { .. }))
        .count();
    assert_eq!(opens, 2, "each land records what the forge holds");
    let pushed = events
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                EventKind::Resource {
                    action: shprd_core::event::ResourceAction::Created,
                    kind: shprd_core::event::ResourceKind::RemoteBranch,
                    ..
                }
            )
        })
        .count();
    assert_eq!(
        pushed, 1,
        "the remote branch is recorded once, not per land"
    );
}

#[test]
fn the_body_records_the_review_marker_and_the_attribution() {
    let fixture = Fixture::new();
    fixture.start();
    fixture.land_a_task("T1");
    fixture.script_forge("{}");
    fixture.ok(&["land"]);
    let calls = fixture.forge_calls();
    let opened = match calls_with(&calls, "create ").first() {
        Some(call) => call.clone(),
        None => panic!("no create call: {calls:?}"),
    };
    let body = match std::fs::read_to_string(body_of(&opened)) {
        Ok(body) => body,
        Err(err) => panic!("read the body: {err}"),
    };
    assert!(body.contains("## Tasks"), "{body}");
    assert!(body.contains("Review: passed by"), "{body}");
    assert!(body.contains("Opened by shprd"), "{body}");
    assert!(!body.contains("Claude Code"), "{body}");

    let degraded = Fixture::new();
    degraded.start();
    degraded.land_a_task_with("T1", true);
    degraded.script_forge("{}");
    degraded.ok(&["land"]);
    let calls = degraded.forge_calls();
    let opened = match calls_with(&calls, "create ").first() {
        Some(call) => call.clone(),
        None => panic!("no create call: {calls:?}"),
    };
    let body = match std::fs::read_to_string(body_of(&opened)) {
        Ok(body) => body,
        Err(err) => panic!("read the body: {err}"),
    };
    assert!(
        body.contains("Review: same vendor (cross-vendor review off)"),
        "{body}"
    );
    assert!(!body.contains("Review: passed by"), "{body}");
}

/// A fixture with one landed task and its pull request open.
fn landed() -> Fixture {
    let fixture = Fixture::new();
    fixture.start();
    fixture.land_a_task("T1");
    fixture.script_forge("{}");
    fixture.ok(&["land"]);
    fixture
}

/// True when `child` is still running, so the caller knows the verb blocked.
fn still_running(child: &mut Child) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Ok(Some(_)) => return false,
            Err(err) => panic!("waiting for the child: {err}"),
        }
    }
    true
}

/// Collects the child's output, failing the test after `secs` instead of
/// hanging: a verb that never gets the lock must fail here, not wedge CI.
fn finish(child: Child, secs: u64) -> Output {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let output = child.wait_with_output();
        let _ = tx.send(output);
    });
    match rx.recv_timeout(Duration::from_secs(secs)) {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => panic!("collecting the child's output: {err}"),
        Err(err) => panic!("the verb did not finish within {secs}s: {err}"),
    }
}

#[test]
fn merge_without_an_opened_pull_request_is_refused() {
    let fixture = Fixture::new();
    fixture.start();
    fixture.land_a_task("T1");
    fixture.script_forge("{}");
    let message = fixture.refused(&["land", "--merge"]);
    assert!(message.contains("no pull request yet"), "{message}");
}

#[test]
fn merge_waits_for_approval_and_merges_once_a_human_approves() {
    let fixture = landed();
    let head = fixture.integration_head();

    fixture.script_forge(&status_script(&head, false, Some(true)));
    let message = fixture.refused(&["land", "--merge"]);
    assert!(
        message.contains("waiting for your approval: run `shprd approve`"),
        "{message}"
    );
    assert!(calls_with(&fixture.forge_calls(), "merge ").is_empty());

    fixture.script_forge(&status_script(&head, true, Some(true)));
    let printed = fixture.ok(&["land", "--merge"]);
    assert!(
        printed.contains("merged https://example.invalid/pull/1"),
        "{printed}"
    );
    assert_eq!(
        calls_with(&fixture.forge_calls(), "merge "),
        vec![format!("merge 1 {head}")],
        "the merge names the commit it merges"
    );
    assert!(fixture.recorded_merge(1), "the merge is in the log");
}

#[test]
fn approve_records_the_human_approval_at_the_integration_head() {
    let fixture = landed();
    let head = fixture.integration_head();
    let printed = fixture.ok(&["approve", "--yes"]);
    assert!(
        printed.contains("approved https://example.invalid/pull/1"),
        "{printed}"
    );
    assert_eq!(fixture.approved_head(), Some(head));
}

/// The approval is pinned to the head the human is shown, so the verb takes the
/// run's integration lock before it reads that head: a sync or a cherry-pick
/// landing meanwhile would otherwise stamp an approval on a moved head.
#[test]
fn approve_waits_for_the_runs_integration_lock() {
    let fixture = landed();
    let head = fixture.integration_head();

    // Another verb is moving the integration head, so the approval must wait.
    let held = fixture.hold_lock();
    let mut child = fixture.spawn(&["approve", "--yes"]);
    assert!(
        still_running(&mut child),
        "approve approved while another verb held the integration lock"
    );
    if let Err(err) = held.unlock() {
        panic!("unlock {}: {err}", fixture.lock_path().display());
    }
    let output = finish(child, 30);
    assert!(
        output.status.success(),
        "approve after the lock was released failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fixture.approved_head(),
        Some(head),
        "the approval names the head it was shown, once it had the lock"
    );
}

#[test]
fn approve_without_a_terminal_and_without_yes_is_refused() {
    let fixture = landed();
    let message = fixture.refused(&["approve"]);
    assert!(message.contains("stdin is not a terminal"), "{message}");
    assert_eq!(fixture.approved_head(), None);
}

#[test]
fn approve_is_refused_for_an_agent_actor_even_with_yes() {
    let fixture = landed();
    let output = match fixture
        .command(&["approve", "--yes"])
        .env("SHPRD_ACTOR", "orchestrator")
        .output()
    {
        Ok(output) => output,
        Err(err) => panic!("running the binary: {err}"),
    };
    assert_eq!(output.status.code(), Some(2));
    let message = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(message.contains("only a human approves"), "{message}");
    assert_eq!(fixture.approved_head(), None, "nothing was written");
}

#[test]
fn approve_without_a_pull_request_is_refused() {
    let fixture = Fixture::new();
    fixture.start();
    fixture.land_a_task("T1");
    let message = fixture.refused(&["approve", "--yes"]);
    assert!(message.contains("no pull request yet"), "{message}");
}

#[test]
fn a_shprd_approval_at_the_head_merges() {
    let fixture = landed();
    let head = fixture.integration_head();
    fixture.ok(&["approve", "--yes"]);
    // The forge still calls the pull request unapproved: its author cannot
    // approve it there, which is the whole point of `shprd approve`.
    fixture.script_forge(&status_script(&head, false, Some(true)));
    let printed = fixture.ok(&["land", "--merge"]);
    assert!(
        printed.contains("merged https://example.invalid/pull/1"),
        "{printed}"
    );
    assert_eq!(
        calls_with(&fixture.forge_calls(), "merge "),
        vec![format!("merge 1 {head}")],
        "the merge names the commit it merges"
    );
    assert!(fixture.recorded_merge(1), "the merge is in the log");
}

#[test]
fn an_approval_of_an_older_head_still_waits() {
    let fixture = landed();
    fixture.ok(&["approve", "--yes"]);
    let approved = fixture.integration_head();
    let worktree = fixture.integration();
    fixture.git_in(
        &worktree,
        &["commit", "--allow-empty", "-m", "after the approval"],
    );
    fixture.ok(&["gate"]);
    let head = fixture.integration_head();
    assert_ne!(head, approved, "the head moved past the approval");
    fixture.script_forge(&status_script(&head, false, Some(true)));
    let message = fixture.refused(&["land", "--merge"]);
    assert!(message.contains("waiting for your approval"), "{message}");
    assert!(calls_with(&fixture.forge_calls(), "merge ").is_empty());
    assert!(!fixture.recorded_merge(1));
}

#[test]
fn checks_that_have_not_passed_are_refused() {
    let fixture = landed();
    let head = fixture.integration_head();
    for checks in [None, Some(false)] {
        fixture.script_forge(&status_script(&head, true, checks));
        let message = fixture.refused(&["land", "--merge"]);
        assert!(message.contains("checks have not passed"), "{message}");
    }
    assert!(calls_with(&fixture.forge_calls(), "merge ").is_empty());
}

#[test]
fn a_stale_head_is_refused() {
    let fixture = landed();
    fixture.script_forge(&status_script("deadbeef", true, Some(true)));
    let message = fixture.refused(&["land", "--merge"]);
    assert!(message.contains("is at head deadbeef"), "{message}");
    assert!(!fixture.recorded_merge(1));
}

#[test]
fn auto_never_merges_into_a_protected_base() {
    let fixture = landed();
    fixture.write_config("auto", None);
    let head = fixture.integration_head();
    fixture.script_forge(&status_script(&head, false, Some(true)));
    let message = fixture.refused(&["land", "--merge"]);
    assert!(
        message.contains("waiting for your approval: run `shprd approve`"),
        "main is protected, so auto still waits: {message}"
    );
    assert!(!fixture.recorded_merge(1));
}

/// A forge script whose pull request #1 is already merged on the forge.
fn merged_script(head: &str) -> String {
    let script = serde_json::json!({
        "status": [{
            "number": 1,
            "url": "https://example.invalid/pull/1",
            "head": INT_BRANCH,
            "approved": true,
            "checks_passed": Some(true),
            "merged": true,
            "head_sha": head,
        }],
    });
    script.to_string()
}

/// Every `PrMerged` head the log recorded, oldest first.
fn merged_heads(fixture: &Fixture) -> Vec<String> {
    fixture
        .events()
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::PrMerged { head, .. } => Some(head),
            _ => None,
        })
        .collect()
}

#[test]
fn a_merge_records_the_branch_so_the_janitor_deletes_it_remotely() {
    let fixture = landed();
    let head = fixture.integration_head();
    fixture.script_forge(&status_script(&head, true, Some(true)));
    fixture.ok(&["land", "--merge"]);
    assert_eq!(
        merged_heads(&fixture),
        vec![INT_BRANCH.to_string()],
        "the merge names the head branch, not its sha"
    );
    let plan = fixture.ok(&["janitor"]);
    assert!(
        plan.contains(&format!("delete remote branch {INT_BRANCH}")),
        "the janitor plans deleting the merged branch remotely: {plan}"
    );
}

#[test]
fn a_merge_done_on_the_forge_is_recorded_once() {
    let fixture = landed();
    let head = fixture.integration_head();
    fixture.script_forge(&merged_script(&head));
    let printed = fixture.ok(&["land", "--merge"]);
    assert!(
        printed.contains("pull request #1 is merged (https://example.invalid/pull/1)"),
        "{printed}"
    );
    assert_eq!(
        merged_heads(&fixture),
        vec![INT_BRANCH.to_string()],
        "the merge GitHub already did is in the log"
    );
    assert!(
        calls_with(&fixture.forge_calls(), "merge ").is_empty(),
        "the forge is not asked for a second merge"
    );
    fixture.ok(&["land", "--merge"]);
    assert_eq!(
        merged_heads(&fixture).len(),
        1,
        "a second land records no second merge"
    );
}

#[test]
fn an_outside_merge_counts_only_at_the_integration_head() {
    let fixture = landed();
    let head = fixture.integration_head();
    let stale = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    fixture.script_forge(&merged_script(stale));
    let message = fixture.refused(&["land", "--merge"]);
    assert!(
        message.contains(
            "the pull request was merged at deadbee, but the integration branch is now at "
        ) && message.contains(&head[..7]),
        "{message}"
    );
    assert!(
        message.contains("open a new pull request with `shprd land`"),
        "{message}"
    );
    assert!(
        merged_heads(&fixture).is_empty(),
        "a merge at an older head is not in the log"
    );

    let fresh = landed();
    let head = fresh.integration_head();
    fresh.script_forge(&merged_script(&head));
    fresh.ok(&["land", "--merge"]);
    assert_eq!(
        merged_heads(&fresh),
        vec![INT_BRANCH.to_string()],
        "a merge at the integration head is in the log"
    );
}

#[test]
fn a_dropped_task_stops_blocking_landing_and_is_listed_in_the_pull_request() {
    // T2 is Working and will never integrate, which is exactly what blocks
    // `land`; the human's drop is what unblocks the run.
    let fixture = Fixture::new();
    fixture.start();
    // T2 works in its own scope, so two live tasks may hold the plan at once.
    fixture.ok(&[
        "agent",
        "task",
        "add",
        "--id",
        "T2",
        "--title",
        "a task",
        "--scope",
        "b.txt",
        "--acceptance",
        "it works",
    ]);
    fixture.ok(&[
        "agent",
        "spawn",
        "--record-only",
        "--task",
        "T2",
        "--attempt",
        "1",
        "--agent",
        "w2",
        "--worktree",
        "/tmp/wt2",
        "--branch",
        "feature/t2",
    ]);
    fixture.land_a_task("T1");
    fixture.script_forge("{");
    let message = fixture.refused(&["land"]);
    assert!(message.contains("is Working"), "{message}");

    let printed = fixture.ok(&[
        "drop",
        "T2",
        "--reason",
        "the human changed their mind",
        "--yes",
    ]);
    assert!(printed.contains("dropped T2"), "{printed}");
    assert!(
        fixture.ok(&["status"]).contains("✔ T2 Done · Dropped"),
        "the task reads dropped"
    );

    fixture.script_forge("{}");
    fixture.ok(&["land"]);
    let calls = fixture.forge_calls();
    let opened = match calls_with(&calls, "create ").first() {
        Some(call) => call.clone(),
        None => panic!("no create call: {calls:?}"),
    };
    let body = match std::fs::read_to_string(body_of(&opened)) {
        Ok(body) => body,
        Err(err) => panic!("read the body: {err}"),
    };
    assert!(
        body.contains("## Dropped\n\n- T2: the human changed their mind"),
        "{body}"
    );
    assert!(
        body.contains("Review: passed by"),
        "the dropped task is not an integrated task to review: {body}"
    );
}

#[test]
fn run_close_archives_the_log_and_the_next_run_starts_with_no_manual_step() {
    // `shprd run close` is exactly what the board's close confirmation runs in
    // its own process, so this is the board's path too.
    let fixture = landed();
    fixture.ok(&["run", "close"]);
    let archived = fixture.root.join(".shprd/runs/r1.jsonl");
    assert!(archived.is_file(), "the finished log is archived");
    assert!(
        !fixture.root.join(".shprd/events.jsonl").exists(),
        "the live log is gone"
    );
    fixture.start_run("r2");
    assert!(
        archived.is_file(),
        "the archive stays after the next run starts"
    );
}

#[test]
fn finish_ends_a_run_whose_remaining_task_was_dropped() {
    // The work landed and merged; the other task was dropped. Nothing is
    // stranded, so this is a normal finish: no `--abandon`, no question.
    let fixture = landed();
    let head = fixture.integration_head();
    fixture.script_forge(&status_script(&head, true, Some(true)));
    fixture.ok(&["land", "--merge"]);
    fixture.working_task("T2");
    fixture.ok(&["drop", "T2", "--reason", "not needed", "--yes"]);

    fixture.ok(&["run", "finish"]);
    let finished = fixture.events().into_iter().rev().find_map(|event| {
        if let EventKind::RunFinished { abandoned } = event.kind {
            Some(abandoned)
        } else {
            None
        }
    });
    assert_eq!(
        finished,
        Some(Vec::new()),
        "the run ended with nothing abandoned"
    );
}

#[test]
fn drop_is_refused_without_a_terminal_and_for_an_agent_actor() {
    let fixture = Fixture::new();
    fixture.start();
    fixture.ok(&[
        "agent",
        "task",
        "add",
        "--id",
        "T2",
        "--title",
        "a task",
        "--scope",
        "b.txt",
        "--acceptance",
        "it works",
    ]);
    let before = fixture.events().len();

    // No terminal and no --yes: nobody answered the question, so nothing is
    // dropped and nothing is written.
    let message = fixture.refused(&["drop", "T2", "--reason", "not needed"]);
    assert!(message.contains("stdin is not a terminal"), "{message}");
    assert_eq!(fixture.events().len(), before, "nothing was logged");

    // An agent pane may not drop its own work, even with `--yes`.
    let output = match fixture
        .command(&["drop", "T2", "--reason", "not needed", "--yes"])
        .env("SHPRD_ACTOR", "orchestrator")
        .output()
    {
        Ok(output) => output,
        Err(err) => panic!("running {BIN}: {err}"),
    };
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("SHPRD_ACTOR=orchestrator"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fixture.events().len(), before, "nothing was logged");
}

#[test]
fn auto_landing_opens_one_task_pull_request_and_merges_it() {
    let (fixture, head) = landing_task_fixture("auto");
    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(true), false));
    let printed = fixture.ok(&["land", "T1"]);
    assert!(
        printed.contains("merged https://example.invalid/pull/1 (task T1)"),
        "{printed}"
    );
    let calls = fixture.forge_calls();
    assert_eq!(calls_with(&calls, "create").len(), 1, "{calls:?}");
    assert_eq!(
        calls_with(&calls, &format!("merge 1 {head}")).len(),
        1,
        "the merge names the commit it merges: {calls:?}"
    );
    // The branch is on the remote, which is what the pull request proposes.
    assert_eq!(
        fixture.git(&["rev-parse", "refs/remotes/origin/shprd/r1/T1"]),
        head
    );
    // The body is the task's own, written under shprd's home, never the repo.
    let body_file = body_of(&calls_with(&calls, "create")[0]);
    let body = match std::fs::read_to_string(&body_file) {
        Ok(body) => body,
        Err(err) => panic!("read {}: {err}", body_file.display()),
    };
    assert!(body.starts_with("Task: T1"), "{body}");
    assert!(body.contains("## Summary\n\ndone"), "{body}");
    assert!(body.contains("Review: passed by"), "{body}");
    assert!(
        body_file.starts_with(&fixture.home),
        "the body lives in shprd's home: {}",
        body_file.display()
    );
    let outcomes = fixture.landed_outcomes("T1");
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert!(
        matches!(&outcomes[0], EventKind::TaskLanded { outcome, head: h, number, base, .. }
            if *outcome == shprd_core::event::LandOutcome::Merged
                && h == &head
                && *number == Some(1)
                && base == "main"),
        "{outcomes:?}"
    );
}

#[test]
fn a_second_landing_of_a_merged_task_records_nothing() {
    let (fixture, head) = landing_task_fixture("auto");
    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(true), false));
    fixture.ok(&["land", "T1"]);
    let before = fixture.events().len();
    let printed = fixture.ok(&["land", "T1"]);
    assert!(
        printed.contains("already merged https://example.invalid/pull/1"),
        "{printed}"
    );
    assert_eq!(
        fixture.events().len(),
        before,
        "a landing that already finished writes no second record"
    );
}

#[test]
fn a_repository_config_merge_auto_with_no_settings_lands_as_ask() {
    let (fixture, head) = landing_task_fixture("ask");
    // No settings: only the repository file, which now says `auto`.
    let _ = std::fs::remove_file(fixture.home.join(".config/shprd/settings.toml"));
    write(
        &fixture.root.join(".shprd/config.toml"),
        "[gates]\nworker = [\"true\"]\nintegration = [\"true\"]\n\n[land]\nmerge = \"auto\"\nprotected = []\n",
    );
    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(true), false));
    let printed = fixture.ok(&["land", "T1"]);
    assert!(
        printed.contains("waiting for your approval"),
        "the repository file cannot turn on auto: {printed}"
    );
    assert!(calls_with(&fixture.forge_calls(), "merge").is_empty());
}

#[test]
fn ask_landing_waits_for_the_human_then_merges_after_approve() {
    let (fixture, head) = landing_task_fixture("ask");
    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(true), false));
    let printed = fixture.ok(&["land", "T1"]);
    assert!(
        printed.contains("waiting for your approval: run `shprd approve T1`"),
        "{printed}"
    );
    assert!(
        calls_with(&fixture.forge_calls(), "merge").is_empty(),
        "nothing merges before the human: {:?}",
        fixture.forge_calls()
    );
    assert!(
        fixture.landed_outcomes("T1").is_empty(),
        "a waiting landing has no outcome"
    );

    let approved = fixture.ok(&["approve", "T1", "--yes"]);
    assert!(
        approved.contains("approved https://example.invalid/pull/1"),
        "{approved}"
    );
    let head_approved = fixture
        .events()
        .into_iter()
        .find_map(|event| match event.kind {
            EventKind::TaskApproved {
                task,
                number,
                head_sha,
            } if task == "T1" && number == 1 => Some(head_sha),
            _ => None,
        });
    assert_eq!(head_approved.as_deref(), Some(head.as_str()));

    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(true), true));
    let printed = fixture.ok(&["land", "T1"]);
    assert!(printed.contains("merged"), "{printed}");
    let outcomes = fixture.landed_outcomes("T1");
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
}

#[test]
fn checks_landing_waits_for_the_checks_and_merges_once_they_pass() {
    let (fixture, head) = landing_task_fixture("checks");
    fixture.script_forge(&task_script("shprd/r1/T1", &head, None, false));
    let printed = fixture.ok(&["land", "T1"]);
    assert!(printed.contains("waiting for its checks"), "{printed}");
    assert!(
        calls_with(&fixture.forge_calls(), "merge").is_empty(),
        "{:?}",
        fixture.forge_calls()
    );

    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(true), true));
    let printed = fixture.ok(&["land", "T1"]);
    assert!(printed.contains("merged"), "{printed}");
    let calls = fixture.forge_calls();
    assert!(
        calls_with(&calls, "create").is_empty(),
        "the open pull request is reused, not opened again: {calls:?}"
    );
    assert_eq!(calls_with(&calls, "edit_body").len(), 1, "{calls:?}");
}

#[test]
fn a_task_without_an_independent_review_is_refused_and_asks_no_forge() {
    let fixture = Fixture::new();
    fixture.write_land_config("auto", &[]);
    fixture.start();
    fixture.passed_task_with("T1", true);
    fixture.script_forge("{}");
    let message = fixture.refused(&["land", "T1"]);
    assert!(message.contains("may not land yet"), "{message}");
    assert!(message.contains("not independent"), "{message}");
    assert!(
        fixture.forge_calls().is_empty(),
        "a refusal asks the forge nothing: {:?}",
        fixture.forge_calls()
    );
}

#[test]
fn a_task_landing_refuses_the_run_level_merge_flag() {
    let fixture = Fixture::new();
    fixture.start();
    let message = fixture.refused(&["land", "T1", "--merge"]);
    assert!(
        message.contains("`--merge` merges the run's pull request"),
        "{message}"
    );
}

#[test]
fn a_dropped_task_has_nothing_to_land() {
    let (fixture, head) = landing_task_fixture("auto");
    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(true), false));
    fixture.ok(&[
        "drop",
        "T1",
        "--reason",
        "the human changed their mind",
        "--yes",
    ]);
    let message = fixture.refused(&["land", "T1"]);
    assert!(message.contains("was dropped"), "{message}");
    assert!(
        fixture.forge_calls().is_empty(),
        "nothing reaches the forge: {:?}",
        fixture.forge_calls()
    );
}

#[test]
fn a_task_whose_checks_failed_is_refused_until_they_pass() {
    let (fixture, head) = landing_task_fixture("checks");
    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(false), false));
    let message = fixture.refused(&["land", "T1"]);
    assert!(message.contains("checks failed"), "{message}");
    assert!(
        calls_with(&fixture.forge_calls(), "merge").is_empty(),
        "{:?}",
        fixture.forge_calls()
    );
    assert!(
        fixture.landed_outcomes("T1").is_empty(),
        "a refused landing records no outcome"
    );
}

#[test]
fn a_protected_base_waits_for_a_human_even_under_auto() {
    let fixture = Fixture::new();
    fixture.write_land_config("auto", &["main"]);
    fixture.start();
    let (_, head) = fixture.landable_task("T1", "shprd/r1/T1");
    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(true), false));
    let printed = fixture.ok(&["land", "T1"]);
    assert!(
        printed.contains("waiting for your approval: run `shprd approve T1`"),
        "{printed}"
    );
    assert!(
        calls_with(&fixture.forge_calls(), "merge").is_empty(),
        "a protected base is never merged without the human: {:?}",
        fixture.forge_calls()
    );
}

/// The cards-hidden-2 bug: a landing after an override merged in shprd's own
/// worktree, wrote `task_landed` with no pull request and moved the local
/// integration ref. A landing goes through the forge, records its pull request
/// number, and leaves the local target branch exactly where it was (origin's).
#[test]
fn an_override_landing_goes_through_the_forge_and_the_local_ref_stays_with_origin() {
    let (fixture, head) = landing_task_fixture("auto");
    fixture.git(&["push", "-q", "origin", "main"]);
    let main_before = fixture.git(&["rev-parse", "main"]);
    assert_eq!(
        fixture.origin_head("main").as_deref(),
        Some(main_before.as_str())
    );

    fixture.ok(&[
        "override",
        "--task",
        "T1",
        "--rule",
        "integrate_after_failed_gate",
        "--reason",
        "release branch",
        "--yes",
    ]);

    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(true), false));
    let printed = fixture.ok(&["land", "T1"]);
    assert!(
        printed.contains("merged https://example.invalid/pull/1"),
        "{printed}"
    );

    // It went through the forge: a pull request was opened and merged.
    let calls = fixture.forge_calls();
    assert_eq!(calls_with(&calls, "create").len(), 1, "{calls:?}");
    assert_eq!(
        calls_with(&calls, &format!("merge 1 {head}")).len(),
        1,
        "{calls:?}"
    );
    // The commits are on origin before the landing is recorded.
    assert_eq!(
        fixture.origin_head("shprd/r1/T1").as_deref(),
        Some(head.as_str())
    );
    // The record names the pull request, never a bare merge.
    let outcomes = fixture.landed_outcomes("T1");
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    match &outcomes[0] {
        EventKind::TaskLanded { number, .. } => assert_eq!(*number, Some(1)),
        other => panic!("not a landing: {other:?}"),
    }
    // The local target ref never moved on its own.
    assert_eq!(fixture.git(&["rev-parse", "main"]), main_before);
    assert_eq!(
        fixture.origin_head("main").as_deref(),
        Some(main_before.as_str())
    );
}

/// A run with its own integration branch (`integration/r1`, cut from `main`)
/// whose `_int` worktree the service left detached at the branch's tip: the run
/// level `land` takes the branch back, pushes it and opens its pull request to
/// the base, with no `shprd/r1/int` branch made beside it.
#[test]
fn a_run_with_its_own_integration_branch_lands_from_a_detached_int_worktree() {
    let fixture = Fixture::new();
    fixture.git(&["push", "origin", "main"]);
    fixture.ok(&[
        "run",
        "start",
        "--run-id",
        "r1",
        "--base",
        "main",
        "--integration",
        "integration/r1",
    ]);
    fixture.land_a_task("T1");
    // What the service's own landing leaves behind: `_int` detached at the tip.
    fixture.git_in(&fixture.integration(), &["switch", "--detach"]);
    let tip = fixture.git(&["rev-parse", "integration/r1"]);
    assert_eq!(fixture.integration_head(), tip);
    fixture.script_forge("{}");

    let printed = fixture.ok(&["land"]);
    assert!(
        printed.contains("https://example.invalid/pull/1"),
        "{printed}"
    );
    assert_eq!(
        fixture.origin_head("integration/r1").as_deref(),
        Some(tip.as_str()),
        "the integration branch reached the origin"
    );
    assert_eq!(
        fixture.origin_head(INT_BRANCH),
        None,
        "no second integration branch was pushed"
    );
    let calls = fixture.forge_calls();
    let created = calls_with(&calls, "create ");
    assert_eq!(created.len(), 1, "{calls:?}");
    assert!(
        created[0].starts_with("create main integration/r1 "),
        "{calls:?}"
    );
}

/// A run with its own integration branch, one landed task and its pull request
/// open on the forge, as `shprd land` leaves it.
fn landed_separate() -> Fixture {
    let fixture = Fixture::new();
    fixture.start_separate();
    fixture.land_a_task("T1");
    fixture.script_forge("{}");
    fixture.ok(&["land"]);
    fixture
}

/// A forge script whose recorded pull request #1 is merged at `head` (a merge
/// commit or a squash: the forge says MERGED either way).
fn squash_merged_script(head: &str) -> String {
    serde_json::json!({
        "status": [{
            "number": 1,
            "url": "https://example.invalid/pull/1",
            "head": SEPARATE_BRANCH,
            "approved": true,
            "checks_passed": true,
            "merged": true,
            "head_sha": head,
        }],
    })
    .to_string()
}

#[test]
fn run_close_ends_a_run_whose_pull_request_was_merged_on_the_forge() {
    let fixture = landed_separate();
    let before = fixture.refused(&["run", "close"]);
    assert!(before.contains("has not merged"), "{before}");
    fixture.script_forge(&squash_merged_script(&fixture.integration_head()));
    fixture.ok(&["run", "close"]);
    assert!(
        fixture.root.join(".shprd/runs/r1.jsonl").is_file(),
        "the run ended and its log is archived, with no abandon"
    );
}

#[test]
fn run_close_finds_a_merged_pull_request_by_its_head_when_none_is_recorded() {
    let fixture = landed_separate();
    // The forge's merged pull request is another number than the recorded one.
    fixture.script_forge(
        &serde_json::json!({
            "merged_prs": [{
                "number": 9,
                "url": "https://example.invalid/pull/9",
                "head": SEPARATE_BRANCH,
            }],
        })
        .to_string(),
    );
    fixture.ok(&["run", "close"]);
    let log =
        std::fs::read_to_string(fixture.root.join(".shprd/runs/r1.jsonl")).unwrap_or_default();
    assert!(
        log.contains("\"pr_merged\"") && log.contains("\"number\":9"),
        "the merge of #9 is in the archived log"
    );
}

#[test]
fn run_close_ends_a_run_whose_work_is_already_in_the_release_target() {
    let fixture = landed_separate();
    let head = fixture.integration_head();
    // The work reached `main` some other way: no merged pull request at all.
    fixture.git(&["push", "origin", &format!("{head}:refs/heads/main")]);
    fixture.script_forge("{}");
    fixture.ok(&["run", "close"]);
    assert!(fixture.root.join(".shprd/runs/r1.jsonl").is_file());
}

#[test]
fn run_close_still_refuses_work_that_is_not_in_the_base() {
    let fixture = landed_separate();
    fixture.script_forge("{}");
    let message = fixture.refused(&["run", "close"]);
    assert!(message.contains("has not merged"), "{message}");
}

#[test]
fn land_after_a_merge_commit_merge_records_it_and_opens_nothing() {
    let fixture = landed_separate();
    fixture.script_forge(&squash_merged_script(&fixture.integration_head()));
    let printed = fixture.ok(&["land"]);
    assert!(printed.contains("is merged"), "{printed}");
    assert!(fixture.recorded_merge(1));
    let calls = fixture.forge_calls();
    assert!(calls_with(&calls, "create ").is_empty(), "{calls:?}");
    assert!(calls_with(&calls, "edit_body").is_empty(), "{calls:?}");
}

#[test]
fn land_with_the_work_already_in_the_base_records_the_pull_request_and_opens_nothing() {
    let fixture = landed_separate();
    let head = fixture.integration_head();
    fixture.git(&["push", "origin", &format!("{head}:refs/heads/main")]);
    fixture.script_forge("{}");
    let printed = fixture.ok(&["land"]);
    assert!(printed.contains("is merged"), "{printed}");
    assert!(fixture.recorded_merge(1));
    let calls = fixture.forge_calls();
    assert!(calls_with(&calls, "create ").is_empty(), "{calls:?}");
}

#[test]
fn land_with_the_work_in_the_base_and_no_pull_request_says_so_and_opens_nothing() {
    let fixture = Fixture::new();
    fixture.start_separate();
    fixture.land_a_task("T1");
    let head = fixture.integration_head();
    fixture.git(&["push", "origin", &format!("{head}:refs/heads/main")]);
    fixture.script_forge("{}");
    let printed = fixture.ok(&["land"]);
    assert!(printed.contains("already in main"), "{printed}");
    let calls = fixture.forge_calls();
    assert!(calls_with(&calls, "create ").is_empty(), "{calls:?}");
    assert!(calls_with(&calls, "edit_body").is_empty(), "{calls:?}");
}

#[test]
fn a_second_land_after_the_merge_is_recorded_opens_nothing() {
    let fixture = landed_separate();
    fixture.script_forge(&squash_merged_script(&fixture.integration_head()));
    fixture.ok(&["land"]);
    assert!(fixture.recorded_merge(1));
    let printed = fixture.ok(&["land"]);
    assert!(printed.contains("is merged"), "{printed}");
    let calls = fixture.forge_calls();
    assert!(calls_with(&calls, "create ").is_empty(), "{calls:?}");
    assert!(calls_with(&calls, "edit_body").is_empty(), "{calls:?}");
}

#[test]
fn run_close_ends_a_run_already_in_the_base_that_never_had_a_pull_request() {
    let fixture = Fixture::new();
    fixture.start_separate();
    fixture.land_a_task("T1");
    let head = fixture.integration_head();
    fixture.git(&["push", "origin", &format!("{head}:refs/heads/main")]);
    fixture.script_forge("{}");
    let printed = fixture.ok(&["land"]);
    assert!(printed.contains("already in main"), "{printed}");
    // The advice it gave works: close ends the run, with no abandon.
    fixture.ok(&["run", "close"]);
    assert!(fixture.root.join(".shprd/runs/r1.jsonl").is_file());
}

#[test]
fn a_coordinator_lands_a_task_as_the_orchestrator_with_no_as_flag() {
    let (fixture, head) = landing_task_fixture("auto");
    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(true), false));
    let output = match fixture
        .command(&["land", "T1"])
        .env("SHPRD_ACTOR", "orchestrator")
        .output()
    {
        Ok(output) => output,
        Err(err) => panic!("running {BIN}: {err}"),
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        printed.contains("merged https://example.invalid/pull/1"),
        "{printed}"
    );
}

#[test]
fn an_agent_land_is_refused_before_anything_is_pushed_or_checked() {
    let (fixture, head) = landing_task_fixture("auto");
    fixture.script_forge(&task_script("shprd/r1/T1", &head, Some(true), false));
    let before = fixture.events().len();
    for args in [&["land", "T1"][..], &["land"][..]] {
        let output = match fixture
            .command(args)
            .env("SHPRD_ACTOR", "agent:claude")
            .output()
        {
            Ok(output) => output,
            Err(err) => panic!("running {BIN}: {err}"),
        };
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let message = String::from_utf8_lossy(&output.stderr).to_string();
        assert!(message.contains("Ask the coordinator"), "{message}");
        assert!(
            message.contains("Nothing was checked or pushed"),
            "{message}"
        );
    }
    assert!(
        fixture.forge_calls().is_empty(),
        "the forge was not touched"
    );
    assert!(
        fixture
            .git(&["ls-remote", "origin", "refs/heads/shprd/r1/T1"])
            .trim()
            .is_empty(),
        "nothing was pushed"
    );
    assert_eq!(fixture.events().len(), before, "nothing was logged");
}
