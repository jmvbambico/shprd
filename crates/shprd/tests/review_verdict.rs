//! End-to-end tests for `shprd agent review-verdict`: the reviewer's findings
//! drive a decision made in code, and a failed round either sends the task back
//! or escalates it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use shprd_core::event::{Actor, Event, EventKind};
use tempfile::TempDir;

mod support;

use support::isolate;

/// The binary under test, built by cargo for this integration test.
const BIN: &str = env!("CARGO_BIN_EXE_shprd");

/// The run id every fixture starts, so a packet folder can be named.
const RUN: &str = "m6";

/// A throwaway repo root, plus the home directory shprd keeps config in.
struct Fixture {
    _repo: TempDir,
    root: PathBuf,
    _home: TempDir,
    home: PathBuf,
}

impl Fixture {
    /// The folder this repository's review packets live under, keyed as the
    /// binary keys it.
    fn reviews(&self) -> PathBuf {
        shprd_git::worktree::Layout::from_settings(&self.home, &self.root).reviews_root()
    }
    /// A repo root and a home whose config allows two review rounds.
    fn new() -> Fixture {
        let repo = temp("repo");
        let home = temp("home");
        let fixture = Fixture {
            root: repo.path().join("root"),
            home: home.path().to_path_buf(),
            _repo: repo,
            _home: home,
        };
        makedir(&fixture.root);
        makedir(&fixture.home.join(".config").join("shprd"));
        let text = "[review]\nmust_fix = \"major\"\nrounds = 2\n";
        write(
            &fixture
                .home
                .join(".config")
                .join("shprd")
                .join("config.toml"),
            text,
        );
        fixture.start();
        fixture
    }

    /// Starts the run the verbs record against.
    fn start(&self) {
        self.ok(&[
            "run",
            "start",
            "--run-id",
            "m6",
            "--base",
            "main",
            "--integration",
            "integration/m6",
        ]);
    }

    /// Adds a task with one scope path and one acceptance line.
    fn add_task(&self, id: &str) {
        self.ok(&[
            "agent",
            "task",
            "add",
            "--id",
            id,
            "--title",
            "a task",
            "--scope",
            "crates/shprd",
            "--acceptance",
            "it works",
        ]);
    }

    /// Runs one attempt: spawn it, then report it completed.
    fn attempt(&self, id: &str, n: u32) {
        let n = n.to_string();
        self.ok(&[
            "agent",
            "spawn",
            "--record-only",
            "--task",
            id,
            "--attempt",
            &n,
            "--agent",
            "w1",
            "--worktree",
            "/tmp/wt",
            "--branch",
            "feature/x",
        ]);
        self.ok(&[
            "agent",
            "report",
            "--check",
            "tests|cargo test|0",
            "--task",
            id,
            "--attempt",
            &n,
            "--status",
            "completed",
            "--summary",
            "did it",
        ]);
    }

    /// Writes `findings` into the packet the reviewer for one attempt owns.
    ///
    /// This is the only file the verdict reads: the reviewer writes it and the
    /// engine decides from it, so a test acts as both.
    fn packet(&self, id: &str, n: u32, findings: &str) -> PathBuf {
        let dir = self.reviews().join(RUN).join(format!("{id}-a{n}"));
        makedir(&dir);
        let path = dir.join("findings.json");
        write(&path, findings);
        path
    }

    /// Appends the review dispatch a verdict needs a reviewer from.
    ///
    /// `shprd agent review` opens a tab in a multiplexer, which no test here
    /// has, so the fact it would record is written directly.
    fn review_requested(&self, id: &str, n: u32, reviewer: &str) {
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
                attempt: n,
                reviewer: reviewer.to_string(),
                degraded: false,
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

    /// Decides the review for one attempt from the packet its reviewer wrote.
    fn review(&self, id: &str, n: u32, findings: &str) -> Output {
        self.review_requested(id, n, "c1");
        self.packet(id, n, findings);
        self.run(&[
            "--as",
            "engine",
            "agent",
            "review-verdict",
            "--task",
            id,
            "--attempt",
            &n.to_string(),
        ])
    }

    /// Runs the binary in `dir`, deciding for itself whether to name a repo.
    ///
    /// `repo` is `Some(path)` when the command names `--repo`, and `None` when
    /// it must find the repository another way; `env` is added to the child's
    /// environment. This is how a caller with a working directory outside the
    /// repository is exercised.
    fn run_in(
        &self,
        dir: &Path,
        args: &[&str],
        repo: Option<&Path>,
        env: &[(&str, &str)],
    ) -> Output {
        let mut all: Vec<String> = Vec::new();
        if let Some(path) = repo {
            all.push("--repo".into());
            all.push(path.display().to_string());
        }
        all.push("--home".into());
        all.push(self.home.display().to_string());
        all.push("--no-dagr".into());
        all.extend(args.iter().map(|arg| (*arg).to_string()));
        let mut command = Command::new(BIN);
        isolate(&mut command, &self.home);
        command.args(&all).current_dir(dir);
        // Never inherit a repo from the test process: the point is where the
        // child's own discovery lands when nothing names one.
        command.env_remove("SHPRD_REPO");
        for (key, value) in env {
            command.env(key, value);
        }
        match command.output() {
            Ok(output) => output,
            Err(err) => panic!("running {BIN} failed: {err}"),
        }
    }

    /// Runs the binary against this fixture's repo and home.
    fn run(&self, args: &[&str]) -> Output {
        let mut all: Vec<String> = vec![
            "--repo".into(),
            self.root.display().to_string(),
            "--home".into(),
            self.home.display().to_string(),
            "--no-dagr".into(),
        ];
        all.extend(args.iter().map(|arg| (*arg).to_string()));
        let mut command = Command::new(BIN);
        isolate(&mut command, &self.home);
        match command.args(&all).output() {
            Ok(output) => output,
            Err(err) => panic!("running {BIN} failed: {err}"),
        }
    }

    /// Runs the binary and asserts it succeeded, returning stdout.
    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "expected success for {args:?}, got {:?}\nstderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }
}

/// A fresh temp dir, panicking rather than returning an error.
fn temp(label: &str) -> TempDir {
    match TempDir::new() {
        Ok(dir) => dir,
        Err(err) => panic!("tempdir for {label} failed: {err}"),
    }
}

/// Creates a directory, panicking on failure.
fn makedir(path: &Path) {
    if let Err(err) = std::fs::create_dir_all(path) {
        panic!("mkdir {}: {err}", path.display());
    }
}

/// Writes a file, panicking on failure.
fn write(path: &Path, text: &str) {
    if let Err(err) = std::fs::write(path, text) {
        panic!("write {}: {err}", path.display());
    }
}

/// The events in the run log, as JSON values.
fn events(root: &Path) -> Vec<Value> {
    let path = root.join(".shprd").join("events.jsonl");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) => panic!("read {}: {err}", path.display()),
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| match serde_json::from_str(line) {
            Ok(value) => value,
            Err(err) => panic!("log line was not JSON ({err}): {line}"),
        })
        .collect()
}

/// The `kind` names in the log, in order.
fn kinds(root: &Path) -> Vec<String> {
    events(root)
        .iter()
        .filter_map(|event| {
            let kind = event.get("kind")?;
            Some(kind.as_str().unwrap_or_default().to_string())
        })
        .collect()
}

/// The first one-line finding, as JSON, with the given severity.
fn finding(severity: &str) -> String {
    format!(
        r#"[{{"severity":"{severity}","title":"a finding","location":null,"detail":"fix it"}}]"#
    )
}

#[test]
fn minor_findings_pass_the_review() {
    let fixture = Fixture::new();
    fixture.add_task("T1");
    fixture.attempt("T1", 1);
    let output = fixture.review("T1", 1, &finding("minor"));
    assert!(
        output.status.success(),
        "a minor-only review should pass, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        stdout.contains("review passed"),
        "expected a pass line, got {stdout:?}"
    );
    let kinds = kinds(&fixture.root);
    assert!(kinds.contains(&String::from("gate_passed")), "{kinds:?}");
    assert!(!kinds.contains(&String::from("gate_failed")), "{kinds:?}");
    assert!(!kinds.contains(&String::from("escalated")), "{kinds:?}");
}

#[test]
fn one_major_finding_fails_and_sends_the_task_back() {
    let fixture = Fixture::new();
    fixture.add_task("T1");
    fixture.attempt("T1", 1);
    let output = fixture.review("T1", 1, &finding("major"));
    assert!(
        output.status.success(),
        "the verb records, it does not fail"
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        stdout.contains("review failed: 1 blocking (send back)"),
        "expected a send-back line, got {stdout:?}"
    );
    let kinds = kinds(&fixture.root);
    assert!(kinds.contains(&String::from("gate_failed")), "{kinds:?}");
    assert!(!kinds.contains(&String::from("escalated")), "{kinds:?}");
}

#[test]
fn the_second_failed_round_escalates_at_rounds_two() {
    let fixture = Fixture::new();
    fixture.add_task("T1");
    fixture.attempt("T1", 1);
    fixture.review("T1", 1, &finding("critical"));
    fixture.attempt("T1", 2);
    let output = fixture.review("T1", 2, &finding("critical"));
    assert!(
        output.status.success(),
        "the verb records, it does not fail"
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        stdout.contains("review failed: 1 blocking (escalated)"),
        "expected an escalated line, got {stdout:?}"
    );
    let log = events(&fixture.root);
    let escalated: Vec<&Value> = log
        .iter()
        .filter(|event| event.get("kind").and_then(Value::as_str) == Some("escalated"))
        .collect();
    assert_eq!(escalated.len(), 1, "expected one escalation in {log:?}");
    let body = match escalated[0].get("body").and_then(Value::as_str) {
        Some(body) => body,
        None => panic!("the card has no body: {:?}", escalated[0]),
    };
    assert!(
        body.starts_with(&shprd_core::gate::rounds_spent_prefix("T1", 2, 2)),
        "{body}"
    );
    assert!(body.contains("a finding"), "it names what failed: {body}");
    for choice in ["retry with another round", "take it as it is", "drop it"] {
        assert!(body.contains(choice), "the card offers its choices: {body}");
    }
}

#[test]
fn bad_findings_exit_2() {
    let fixture = Fixture::new();
    fixture.add_task("T1");
    fixture.attempt("T1", 1);
    for text in ["not json", &finding("blocker")] {
        let output = fixture.review("T1", 1, text);
        assert_eq!(
            output.status.code(),
            Some(2),
            "expected exit 2 for {text:?}, stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn a_passed_review_keeps_its_minor_findings() {
    // A pass with minor findings still carries them: the pull request body
    // prints the gate's findings, and an empty list would hide advice the
    // reviewer gave.
    let fixture = Fixture::new();
    fixture.add_task("T1");
    fixture.attempt("T1", 1);
    let output = fixture.review("T1", 1, &finding("minor"));
    assert!(output.status.success(), "a minor-only review should pass");
    let log = events(&fixture.root);
    let passed = log
        .iter()
        .find(|event| event.get("kind").and_then(Value::as_str) == Some("gate_passed"))
        .unwrap_or_else(|| panic!("no gate_passed event in {log:?}"));
    let findings = passed
        .get("findings")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("the pass recorded no findings list: {passed:?}"));
    assert_eq!(findings.len(), 1, "the pass lost its finding: {passed:?}");
    assert_eq!(
        findings[0].get("title").and_then(Value::as_str),
        Some("a finding")
    );
}

#[test]
fn the_verdict_records_the_reviewer_and_the_packet_hash() {
    // Provenance is the point: the gate result names the reviewer the dispatch
    // recorded and pins the exact bytes it decided, so a reader can tell the
    // verdict came from the reviewer's packet and not from a caller's file.
    let fixture = Fixture::new();
    fixture.add_task("T1");
    fixture.attempt("T1", 1);
    let text = finding("major");
    fixture.review_requested("T1", 1, "c1");
    fixture.packet("T1", 1, &text);
    let output = fixture.run(&[
        "--as",
        "engine",
        "agent",
        "review-verdict",
        "--task",
        "T1",
        "--attempt",
        "1",
    ]);
    assert!(
        output.status.success(),
        "the verb records, it does not fail: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let log = events(&fixture.root);
    let failed = log
        .iter()
        .find(|event| event.get("kind").and_then(Value::as_str) == Some("gate_failed"))
        .unwrap_or_else(|| panic!("no gate_failed event in {log:?}"));
    let source = failed
        .get("source")
        .unwrap_or_else(|| panic!("the verdict recorded no provenance: {failed:?}"));
    assert_eq!(
        source.get("reviewer").and_then(Value::as_str),
        Some("c1"),
        "{source:?}"
    );
    assert_eq!(
        source.get("findings_sha256").and_then(Value::as_str),
        Some(shprd_core::hash::sha256_hex(text.as_bytes()).as_str()),
        "{source:?}"
    );
}

#[test]
fn the_orchestrator_cannot_record_a_review_verdict() {
    // The bug this guards against: the orchestrator ran the verb itself and the
    // pull request claimed a cross-vendor review nothing had performed. A
    // review is the engine's to record from the reviewer's packet, and a human
    // who wants past one uses `shprd override`, which says so in the log.
    for actor in ["orchestrator", "human", "agent:claude"] {
        let fixture = Fixture::new();
        fixture.add_task("T1");
        fixture.attempt("T1", 1);
        fixture.review_requested("T1", 1, "c1");
        fixture.packet("T1", 1, &finding("minor"));
        let output = fixture.run(&[
            "--as",
            actor,
            "agent",
            "review-verdict",
            "--task",
            "T1",
            "--attempt",
            "1",
        ]);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{actor} recorded a verdict: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("a review verdict is the engine's to record"),
            "{actor}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let kinds = kinds(&fixture.root);
        assert!(
            !kinds.contains(&String::from("gate_passed")),
            "{actor} left a pass in the log: {kinds:?}"
        );
    }
}

#[test]
fn findings_outside_the_packet_are_not_a_verdict() {
    // There is no `--findings`: the only file a verdict reads is the one the
    // reviewer wrote into its packet.
    let fixture = Fixture::new();
    fixture.add_task("T1");
    fixture.attempt("T1", 1);
    let outside = fixture.root.join("findings.json");
    write(&outside, &finding("minor"));
    let output = fixture.run(&[
        "--as",
        "engine",
        "agent",
        "review-verdict",
        "--task",
        "T1",
        "--attempt",
        "1",
        "--findings",
        &outside.display().to_string(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "a caller-named findings file must be refused, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn the_verdict_runs_from_a_directory_outside_the_repository() {
    // A reviewer's packet folder is not a git repository, so `git rev-parse`
    // there fails: the verb has to be told where the run's log is, either with
    // `--repo` or with `SHPRD_REPO`.
    let elsewhere = temp("outside");
    for repo_env in [false, true] {
        let fixture = Fixture::new();
        fixture.add_task("T1");
        fixture.attempt("T1", 1);
        fixture.review_requested("T1", 1, "c1");
        fixture.packet("T1", 1, &finding("minor"));
        let args = [
            "--as",
            "engine",
            "agent",
            "review-verdict",
            "--task",
            "T1",
            "--attempt",
            "1",
        ];
        // `--repo`, then the environment variable, then nothing.
        let (repo, env): (Option<&Path>, Vec<(&str, &str)>) = if repo_env {
            (
                None,
                vec![("SHPRD_REPO", fixture.root.to_str().unwrap_or_default())],
            )
        } else {
            (Some(fixture.root.as_path()), Vec::new())
        };
        let output = fixture.run_in(elsewhere.path(), &args, repo, &env);
        assert!(
            output.status.success(),
            "the verdict failed outside a repository (repo: {repo:?}, env: {env:?}): {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        assert!(stdout.contains("review passed"), "{stdout:?}");
    }
}

#[test]
fn a_review_decided_by_another_caller_is_said_once() {
    // The M9 gate's second run found a `shprd watch` and the service's own pass
    // both deciding one reviewer's packet. Both plan from a state that says the
    // review is owed, so the log under its lock is what refuses the second
    // verdict — and the verb that loses that race says the review is decided
    // instead of recording it twice or failing.
    let fixture = Fixture::new();
    fixture.add_task("T1");
    fixture.attempt("T1", 1);
    let first = fixture.review("T1", 1, &finding("minor"));
    assert!(first.status.success(), "the first verdict is recorded");
    assert_eq!(
        kinds(&fixture.root)
            .iter()
            .filter(|k| *k == "gate_passed")
            .count(),
        1
    );

    // The other decider runs the same verb on the same settled packet.
    let second = fixture.run(&[
        "--as",
        "engine",
        "agent",
        "review-verdict",
        "--task",
        "T1",
        "--attempt",
        "1",
    ]);
    assert!(
        second.status.success(),
        "losing the race is not a failure: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        stdout.contains("review already decided"),
        "the losing caller says so, got {stdout:?}"
    );
    assert_eq!(
        kinds(&fixture.root)
            .iter()
            .filter(|kind| *kind == "gate_passed")
            .count(),
        1,
        "one review, one verdict"
    );
}
