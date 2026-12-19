//! End-to-end for `shprd tick`: the advance pass moves a run on by itself.
//!
//! One scenario, driven through the real binary: two tasks, `B` waiting on `A`
//! with `--dep`, `[land] merge = "auto"`. The first pass starts `A` (and not
//! `B`, whose dependency has not landed); `A` hands in and is reviewed; the next
//! pass lands it under `auto`; the pass after that starts `B`.
//!
//! The forge is the scripted one `shprd land` already honours
//! (`SHPRD_FAKE_FORGE`), and the start records the attempt instead of opening a
//! terminal tab (`SHPRD_TICK_RECORD_ONLY`), so nothing here needs a multiplexer,
//! an installed agent CLI or a network.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use shprd_core::event::{Actor, Event, EventKind};
use tempfile::TempDir;

mod support;

use support::isolate;

/// The binary under test, built by cargo for this integration test.
const BIN: &str = env!("CARGO_BIN_EXE_shprd");

/// The variable that points the pass at a scripted forge.
const FAKE_FORGE: &str = "SHPRD_FAKE_FORGE";

/// The variable that makes a pass record its start instead of launching a CLI.
const RECORD_ONLY: &str = "SHPRD_TICK_RECORD_ONLY";

/// The variable that names the actor, which a worker's own shell may have set.
const ACTOR_ENV: &str = "SHPRD_ACTOR";

/// A repository on `main`, a bare `origin`, a home, and a config with a policy.
struct Fixture {
    /// Keeps the temp directory alive.
    _temp: TempDir,
    /// The repository the run works on.
    root: PathBuf,
    /// The home whose `.shprd` holds worktrees, briefs and locks.
    home: PathBuf,
    /// The bare repository standing in for the remote.
    origin: PathBuf,
}

impl Fixture {
    /// A repository with one commit on `main`, pushed to a bare `origin`.
    fn new(merge: &str) -> Fixture {
        let temp = TempDir::new().expect("temp dir");
        let root = temp.path().join("repo");
        let home = temp.path().join("home");
        let origin = temp.path().join("origin.git");
        std::fs::create_dir_all(&root).expect("mkdir the repo");
        std::fs::create_dir_all(&home).expect("mkdir the home");
        let fixture = Fixture {
            _temp: temp,
            root,
            home,
            origin,
        };
        fixture.git(&[
            "init",
            "--bare",
            fixture.origin.to_str().expect("a text path"),
        ]);
        fixture.git(&["init", "-b", "main"]);
        fixture.git(&["config", "user.name", "shprd tests"]);
        fixture.git(&["config", "user.email", "tests@example.invalid"]);
        fixture.git(&["config", "commit.gpgsign", "false"]);
        fixture.git(&[
            "remote",
            "add",
            "origin",
            fixture.origin.to_str().expect("a text path"),
        ]);
        std::fs::write(fixture.root.join("a.txt"), "one\n").expect("write the seed");
        fixture.git(&["add", "--", "a.txt"]);
        fixture.git(&["commit", "-m", "seed"]);
        fixture.git(&["push", "-u", "origin", "main"]);
        fixture.write_config(merge);
        fixture
    }

    /// Writes `.shprd/config.toml`: one running task, and no protected branch.
    ///
    /// `main` is unprotected on purpose: the default list protects it, and a
    /// protected branch always asks, which would never exercise `auto`.
    fn write_config(&self, merge: &str) {
        let dir = self.root.join(".shprd");
        std::fs::create_dir_all(&dir).expect("mkdir .shprd");
        let body =
            "[gates]\nworker = [\"true\"]\n\n[tick]\nmax_running = 1\n\n[land]\nprotected = []\n";
        std::fs::write(dir.join("config.toml"), body).expect("write the config");
        {
            let dir = self.home.join(".config").join("shprd");
            std::fs::create_dir_all(&dir).expect("mkdir the settings dir");
            std::fs::write(
                dir.join("settings.toml"),
                format!("version = 1\n\n[tasks]\nmerge = \"{merge}\"\n"),
            )
            .expect("write the settings");
        }
    }

    /// Runs git in the repository, asserting success.
    fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.root.clone(), args)
    }

    /// Runs git in `dir`, asserting success, and returns its trimmed stdout.
    fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// The folder this repository's review packets live under, keyed as the
    /// binary keys it.
    fn packets(&self) -> PathBuf {
        shprd_git::worktree::Layout::from_settings(&self.home, &self.root).reviews_root()
    }

    /// The scripted forge's file.
    fn forge_script(&self) -> PathBuf {
        self.home.join("forge.json")
    }

    /// Writes the script the forge answers from.
    fn script_forge(&self, script: &Value) {
        std::fs::write(self.forge_script(), script.to_string()).expect("write the forge script");
    }

    /// Every call the scripted forge recorded, one per line.
    fn forge_calls(&self) -> Vec<String> {
        let path = PathBuf::from(format!("{}.calls", self.forge_script().display()));
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// One command against this fixture.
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
        // A pass asks the host what is live and can start a task in a tab, so a
        // pass that inherited the pane's socket would work in the person's own
        // herdr session. It gets a socket that does not exist instead.
        isolate(&mut command, &self.home);
        command
            .args(&all)
            .env(FAKE_FORGE, self.forge_script().display().to_string())
            .env(RECORD_ONLY, "1")
            // This fixture's own XDG directories: a pass's discovery files and
            // its last-pass record belong in the temp home, never in the
            // developer's or the runner's real ones.
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_STATE_HOME", self.home.join(".local").join("state"))
            .env("XDG_DATA_HOME", self.home.join(".local").join("share"))
            .env_remove(ACTOR_ENV);
        command
    }

    /// Runs the binary against this fixture.
    fn run(&self, args: &[&str]) -> Output {
        if !self.forge_script().exists() {
            self.script_forge(&serde_json::json!({}));
        }
        self.command(args).output().expect("the binary runs")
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

    /// Runs one tick pass with `--json` and parses its document.
    fn tick(&self) -> Vec<Value> {
        let text = self.ok(&["tick", "--once", "--json"]);
        let value: Value = serde_json::from_str(&text)
            .unwrap_or_else(|err| panic!("the tick document did not parse: {err}\n{text}"));
        value
            .get("steps")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| panic!("the tick document has no steps: {text}"))
    }

    /// Starts run `r1` on `main`.
    fn start(&self) {
        // The run lands on `main`, which git lets one worktree hold: the
        // checkout lets go of it first, as `run start` asks of a person.
        self.git(&["switch", "--detach"]);
        self.ok(&[
            "run",
            "start",
            "--run-id",
            "r1",
            "--base",
            "main",
            "--integration",
            "main",
        ]);
    }

    /// Adds task `id`, optionally waiting on `dep`.
    fn add_task(&self, id: &str, scope: &str, dep: Option<&str>) {
        let mut args = vec![
            "agent",
            "task",
            "add",
            "--id",
            id,
            "--title",
            "a task",
            "--scope",
            scope,
            "--acceptance",
            "it works",
            "--start",
        ];
        if let Some(dep) = dep {
            args.push("--dep");
            args.push(dep);
        }
        self.ok(&args);
    }

    /// Every event in the log, oldest first.
    fn events(&self) -> Vec<Event> {
        let path = self.root.join(".shprd").join("events.jsonl");
        let text = std::fs::read_to_string(&path).expect("read the log");
        text.lines()
            .map(|line| serde_json::from_str::<Event>(line).expect("an event line"))
            .collect()
    }

    /// The attempt the log recorded for `task`, as (worktree, branch).
    fn attempt_of(&self, task: &str) -> (PathBuf, String) {
        let state = shprd_core::state::RunState::fold(&self.events()).expect("the log folds");
        let found = state
            .tasks
            .get(task)
            .and_then(|found| found.latest_attempt())
            .unwrap_or_else(|| panic!("task {task} has no attempt"));
        (PathBuf::from(&found.worktree), found.branch.clone())
    }

    /// Appends a review dispatch, which `agent review` would record.
    ///
    /// The verb opens a reviewer tab in a multiplexer, which no test here has,
    /// so the fact it would record is written directly — as `tests/land.rs` does.
    fn review_requested(&self, id: &str, reviewer: &str) {
        self.review_requested_attempt(id, 1, reviewer);
    }

    /// [`review_requested`] for one named attempt.
    fn review_requested_attempt(&self, id: &str, attempt: u32, reviewer: &str) {
        // The verb records the commit its diff ended at: the branch's tip.
        let (worktree, _branch) = self.attempt_of(id);
        let head = self.git_in(&worktree, &["rev-parse", "HEAD"]);
        let path = self.root.join(".shprd").join("events.jsonl");
        let text = std::fs::read_to_string(&path).expect("read the log");
        let seq = text.lines().count() as u64 + 1;
        let event = Event {
            seq,
            at_ms: 1_700_000_000_000 + seq,
            actor: Actor::Human,
            kind: EventKind::ReviewRequested {
                task: id.to_string(),
                attempt,
                reviewer: reviewer.to_string(),
                degraded: false,
                note: None,
                head: Some(head),
            },
        };
        let line = serde_json::to_string(&event).expect("serialize the request");
        std::fs::write(&path, format!("{text}{line}\n")).expect("append the request");
    }

    /// A hand-in whose attempt made no commit of its own, and named none.
    ///
    /// The worktree is left exactly as it branched and the hand-in names no
    /// commit, so the landing has nothing to push and nothing of the branch's
    /// own to merge: the one outcome that moves nothing, `NothingToMerge`.
    fn hand_in_without_a_commit(&self, id: &str) -> String {
        let (worktree, _branch) = self.attempt_of(id);
        let head = self.git_in(&worktree, &["rev-parse", "HEAD"]);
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
            "nothing to change after all",
            "--changed",
            &format!("task-{id}.txt"),
        ]);
        self.review_requested(id, "c1");
        let packet = self.packets().join("r1").join(format!("{id}-a1"));
        std::fs::create_dir_all(&packet).expect("mkdir the packet");
        std::fs::write(packet.join("findings.json"), "[]").expect("write the findings");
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
        head
    }

    /// Drives `id` from started to ready to land: a commit, a hand-in with a
    /// passing check, an independent review and a passing review gate.
    fn hand_in(&self, id: &str) -> String {
        self.hand_in_round(id, 1, "[]")
    }

    /// One attempt of `id` handing in, reviewed with `findings`.
    ///
    /// A blocking finding fails the review and leaves the task `Failed`; `[]`
    /// passes it.
    fn hand_in_round(&self, id: &str, attempt: u32, findings: &str) -> String {
        let (worktree, _branch) = self.attempt_of(id);
        // A file name of its own: `a.txt` and `A.txt` are one file on a
        // case-insensitive disk, which would make the commit below empty. The
        // attempt is in the content, so a round after another commits afresh.
        let name = format!("task-{id}.txt");
        std::fs::write(
            worktree.join(&name),
            format!("the task's work, round {attempt}\n"),
        )
        .expect("write the task's file");
        self.git_in(&worktree, &["add", "--", &name]);
        self.git_in(&worktree, &["commit", "-m", "the task's work"]);
        let head = self.git_in(&worktree, &["rev-parse", "HEAD"]);
        self.ok(&[
            "agent",
            "report",
            "--check",
            "tests|cargo test|0",
            "--task",
            id,
            "--attempt",
            &attempt.to_string(),
            "--status",
            "completed",
            "--summary",
            "done",
            "--changed",
            &name,
            "--commit",
            &head,
        ]);
        self.review_requested_attempt(id, attempt, "c1");
        let packet = self.packets().join("r1").join(format!("{id}-a{attempt}"));
        std::fs::create_dir_all(&packet).expect("mkdir the packet");
        std::fs::write(packet.join("findings.json"), findings).expect("write the findings");
        self.ok(&[
            "--as",
            "engine",
            "agent",
            "review-verdict",
            "--task",
            id,
            "--attempt",
            &attempt.to_string(),
        ]);
        head
    }
}

/// A forge script with one pull request for `task`'s branch, open at `head`,
/// with passing checks and not merged.
///
/// The open row is what lets the pass find the pull request by the task's
/// branch — the same question `shprd land` asks — so the status below is the
/// one the tick reads.
fn forge_at(task: &str, head: &str) -> Value {
    serde_json::json!({
        "open": [{
            "number": 1,
            "url": "https://example.invalid/pull/1",
            "head": format!("shprd/r1/{task}"),
        }],
        "status": [{
            "number": 1,
            "approved": false,
            "checks_passed": true,
            "merged": false,
            "head_sha": head,
        }],
        "next_number": 1,
    })
}

/// The actions a pass reported, in order, as `action:task` pairs.
fn actions(steps: &[Value]) -> Vec<String> {
    steps
        .iter()
        .map(|step| {
            let action = step
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            let task = step
                .get("task")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            format!("{action}:{task}")
        })
        .collect()
}

#[test]
fn the_tick_starts_a_task_lands_it_and_then_starts_the_next() {
    let fixture = Fixture::new("auto");
    fixture.start();
    fixture.add_task("A", "task-A.txt", None);
    fixture.add_task("B", "task-B.txt", Some("A"));

    // Pass 1: A starts. B waits, because A has not landed yet — and the cap of
    // one running task would hold it back anyway.
    let steps = fixture.tick();
    assert_eq!(actions(&steps), vec!["start:A".to_string()], "{steps:?}");
    assert!(
        steps[0]["ok"].as_bool().unwrap_or(false),
        "the start worked: {steps:?}"
    );

    // A hands in and is reviewed; the forge reports its pull request open.
    let head = fixture.hand_in("A");
    fixture.script_forge(&forge_at("A", &head));

    // Pass 2: A is ready to land and the policy is `auto`, so it lands. B still
    // waits: the landing happens in this very pass, so nothing may start beside
    // it and B's dependency was unmet when the pass was planned.
    let steps = fixture.tick();
    assert_eq!(actions(&steps), vec!["land:A".to_string()], "{steps:?}");
    assert!(
        steps[0]["ok"].as_bool().unwrap_or(false),
        "the landing worked: {steps:?}"
    );
    let state = shprd_core::state::RunState::fold(&fixture.events()).expect("the log folds");
    assert_eq!(
        state.tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Integrated),
        "A landed"
    );
    assert!(
        fixture
            .forge_calls()
            .iter()
            .any(|call| call.starts_with("merge 1 ")),
        "the forge was asked to merge: {:?}",
        fixture.forge_calls()
    );

    // Pass 3: A is in, so B's `--after` wait is over and it starts.
    let steps = fixture.tick();
    assert_eq!(actions(&steps), vec!["start:B".to_string()], "{steps:?}");

    // Pass 4: nothing is left to do, and a pass that found nothing says so.
    let steps = fixture.tick();
    assert!(steps.is_empty(), "the run is as far as it goes: {steps:?}");
}

#[test]
fn a_failed_review_is_sent_back_by_the_pass_and_the_next_round_lands() {
    // Bug 2 of the M9 gate, through the real binary: a review that failed with
    // a round left sends the task back by itself, and the attempt after it lands
    // under `auto` with no hand work at all.
    let fixture = Fixture::new("auto");
    fixture.start();
    fixture.add_task("A", "task-A.txt", None);

    // Pass 1: A starts.
    let steps = fixture.tick();
    assert_eq!(actions(&steps), vec!["start:A".to_string()], "{steps:?}");

    // Attempt 1 hands in, and its review blocks.
    fixture.hand_in_round(
        "A",
        1,
        r#"[{"severity":"major","title":"the retry loses the batch","detail":"do not"}]"#,
    );
    let state = shprd_core::state::RunState::fold(&fixture.events()).expect("the log folds");
    assert_eq!(
        state.tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Failed),
        "a blocking review fails the attempt"
    );

    // Pass 2: the pass sends it back by itself, with no `agent spawn` by hand.
    let steps = fixture.tick();
    assert_eq!(
        actions(&steps),
        vec!["send_back:A".to_string()],
        "{steps:?}"
    );
    assert!(
        steps[0]["ok"].as_bool().unwrap_or(false),
        "the send-back worked: {steps:?}"
    );
    let state = shprd_core::state::RunState::fold(&fixture.events()).expect("the log folds");
    let task = state.tasks.get("A").expect("the task");
    assert_eq!(
        task.attempts.last().map(|attempt| attempt.n),
        Some(2),
        "the pass started the second attempt"
    );

    // The next round fixes it; its review passes and it lands under `auto`.
    let head = fixture.hand_in_round("A", 2, "[]");
    fixture.script_forge(&forge_at("A", &head));
    let steps = fixture.tick();
    assert_eq!(actions(&steps), vec!["land:A".to_string()], "{steps:?}");
    assert!(
        steps[0]["ok"].as_bool().unwrap_or(false),
        "the landing worked: {steps:?}"
    );
    let state = shprd_core::state::RunState::fold(&fixture.events()).expect("the log folds");
    assert_eq!(
        state.tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Integrated),
        "the loop closed"
    );
    assert!(
        fixture
            .forge_calls()
            .iter()
            .any(|call| call.starts_with("merge 1 ")),
        "the forge was asked to merge: {:?}",
        fixture.forge_calls()
    );

    // And it is quiet: nothing is left to plan.
    let steps = fixture.tick();
    assert!(steps.is_empty(), "{steps:?}");
}

#[test]
fn a_second_pass_over_the_same_state_repeats_nothing() {
    let fixture = Fixture::new("auto");
    fixture.start();
    fixture.add_task("A", "task-A.txt", None);

    let first = fixture.tick();
    assert_eq!(actions(&first), vec!["start:A".to_string()], "{first:?}");

    // The second pass must not start A again: its attempt is recorded, so it is
    // Working rather than Queued.
    let second = fixture.tick();
    assert!(
        second.is_empty(),
        "A was started once, not twice: {second:?}"
    );
    let state = shprd_core::state::RunState::fold(&fixture.events()).expect("the log folds");
    let attempts = state
        .tasks
        .get("A")
        .map(|task| task.attempts.len())
        .unwrap_or(0);
    assert_eq!(attempts, 1, "A has one attempt");
}

#[test]
fn a_repository_config_merge_auto_with_no_settings_resolves_to_ask() {
    let fixture = Fixture::new("ask");
    // The person's settings are gone; the repository file now says `auto`.
    std::fs::remove_file(fixture.home.join(".config/shprd/settings.toml")).expect("no settings");
    std::fs::write(
        fixture.root.join(".shprd/config.toml"),
        "[gates]\nworker = [\"true\"]\n\n[tick]\nmax_running = 1\n\n[land]\nmerge = \"auto\"\nprotected = []\n",
    )
    .expect("write the repo config");
    fixture.start();
    fixture.add_task("A", "task-A.txt", None);
    fixture.tick();
    let head = fixture.hand_in("A");
    fixture.script_forge(&forge_at("A", &head));
    let first = fixture.tick();
    assert_eq!(
        actions(&first),
        vec!["needs_you:A".to_string()],
        "a repository file cannot turn on auto: {first:?}"
    );
}

#[test]
fn a_needs_you_is_recorded_once_and_never_repeated() {
    let fixture = Fixture::new("ask");
    fixture.start();
    fixture.add_task("A", "task-A.txt", None);
    fixture.tick();
    let head = fixture.hand_in("A");
    fixture.script_forge(&forge_at("A", &head));

    let first = fixture.tick();
    assert_eq!(
        actions(&first),
        vec!["needs_you:A".to_string()],
        "the ask policy says so once: {first:?}"
    );
    let second = fixture.tick();
    assert!(
        second.is_empty(),
        "the ask was already recorded: {second:?}"
    );
    let asked = fixture
        .events()
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                EventKind::Escalated { task: Some(task), .. } if task == "A"
            )
        })
        .count();
    assert_eq!(asked, 1, "one escalation, not one per pass");
    assert!(
        !fixture
            .forge_calls()
            .iter()
            .any(|call| call.starts_with("merge ")),
        "an ask policy never merges: {:?}",
        fixture.forge_calls()
    );
}

#[test]
fn a_pull_request_merged_outside_shprd_is_recorded_as_landed() {
    let fixture = Fixture::new("ask");
    fixture.start();
    fixture.add_task("A", "task-A.txt", None);
    fixture.add_task("B", "task-B.txt", Some("A"));
    fixture.tick();
    let head = fixture.hand_in("A");
    let mut script = forge_at("A", &head);
    script["status"][0]["merged"] = serde_json::json!(true);
    fixture.script_forge(&script);

    let steps = fixture.tick();
    assert_eq!(
        actions(&steps),
        vec!["mark_landed:A".to_string()],
        "{steps:?}"
    );
    assert!(
        steps[0]["ok"].as_bool().unwrap_or(false),
        "the record worked: {steps:?}"
    );
    let state = shprd_core::state::RunState::fold(&fixture.events()).expect("the log folds");
    assert_eq!(
        state.tasks.get("A").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Integrated)
    );
    // The merge was somebody else's, so the pass never asked the forge to make
    // one: it only read.
    assert!(
        !fixture
            .forge_calls()
            .iter()
            .any(|call| call.starts_with("merge ") || call.starts_with("create ")),
        "nothing was merged or opened: {:?}",
        fixture.forge_calls()
    );
}

#[test]
fn a_branch_with_nothing_of_its_own_is_landed_once_and_not_every_pass() {
    // The reviewer of this task found the hole: a landing that finds nothing of
    // the branch's own to merge moves nothing, so the fold kept no trace of it
    // and every later pass landed the same attempt again. It is recorded once
    // now, and the pass after it has nothing left to do.
    let fixture = Fixture::new("auto");
    fixture.start();
    fixture.add_task("A", "task-A.txt", None);
    fixture.tick();
    // The attempt is ready to land but commits nothing: its worktree is exactly
    // what it branched from.
    let head = fixture.hand_in_without_a_commit("A");
    fixture.script_forge(&forge_at("A", &head));

    let first = fixture.tick();
    assert_eq!(actions(&first), vec!["land:A".to_string()], "{first:?}");
    assert!(
        first[0]["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("nothing to merge"),
        "the landing found nothing of its own: {first:?}"
    );
    let recorded = fixture
        .events()
        .iter()
        .filter(|event| matches!(&event.kind, EventKind::TaskLanded { task, .. } if task == "A"))
        .count();
    assert_eq!(recorded, 1, "one landing recorded, not one per pass");

    let second = fixture.tick();
    assert!(
        second.is_empty(),
        "the same attempt is not landed twice: {second:?}"
    );
    let recorded = fixture
        .events()
        .iter()
        .filter(|event| matches!(&event.kind, EventKind::TaskLanded { task, .. } if task == "A"))
        .count();
    assert_eq!(recorded, 1, "and still exactly one, after a second pass");
}

#[test]
fn the_pass_prints_a_document_a_script_can_read() {
    let fixture = Fixture::new("auto");
    fixture.start();
    fixture.add_task("A", "task-A.txt", None);
    let text = fixture.ok(&["tick", "--once", "--json"]);
    let value: Value = serde_json::from_str(&text).expect("the document parses");
    let steps = value["steps"].as_array().expect("steps is a list");
    assert_eq!(steps.len(), 1);
    let step = &steps[0];
    for key in ["action", "task", "ok", "detail"] {
        assert!(step.get(key).is_some(), "a step carries {key}: {step}");
    }
    assert_eq!(step["action"], "start");
    assert_eq!(step["task"], "A");
    assert!(step["seq"].as_u64().is_some(), "the log line is named");

    // The human line, without `--json`, says the same thing in one line.
    let line = fixture.ok(&["tick", "--once"]);
    assert!(line.starts_with("ok nothing to advance"), "{line:?}");
}

/// A task added with `--queue` is held: a pass leaves it alone and spawns nothing.
#[test]
fn a_pass_leaves_a_queued_task_alone() {
    let fixture = Fixture::new("auto");
    fixture.start();
    fixture.ok(&[
        "agent",
        "task",
        "add",
        "--id",
        "Q1",
        "--title",
        "a task",
        "--scope",
        "task-Q.txt",
        "--acceptance",
        "it works",
        "--queue",
    ]);
    fixture.script_forge(&serde_json::json!({}));
    let line = fixture.ok(&["tick", "--once"]);
    assert!(line.starts_with("ok nothing to advance"), "{line:?}");
    let spawned = fixture
        .events()
        .iter()
        .filter(|event| matches!(event.kind, EventKind::Spawned { .. }))
        .count();
    assert_eq!(spawned, 0, "a queued task is not started");
}

/// Two passes at the same moment plan the same start. One starts the task; the
/// other finds it running and leaves it alone, quietly: exactly one spawn, no
/// failed step and no "Waiting:" line.
#[test]
fn two_passes_at_once_start_a_queued_task_exactly_once() {
    for round in 0..4 {
        let fixture = Fixture::new("auto");
        fixture.start();
        fixture.add_task(&format!("A{round}"), "task-A.txt", None);
        fixture.script_forge(&serde_json::json!({}));
        let spawn = || {
            fixture
                .command(&["tick", "--once", "--json"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("the binary starts")
        };
        let (first, second) = (spawn(), spawn());
        for child in [first, second] {
            let output = child.wait_with_output().expect("the pass ends");
            let text = String::from_utf8_lossy(&output.stdout).to_string();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let value: Value = serde_json::from_str(&text).expect("the tick document");
            let steps = value["steps"].as_array().cloned().unwrap_or_default();
            assert!(
                steps
                    .iter()
                    .all(|step| step["ok"].as_bool().unwrap_or(false)),
                "no step failed: {text}"
            );
        }
        let events = fixture.events();
        let spawned = events
            .iter()
            .filter(|event| matches!(event.kind, EventKind::Spawned { .. }))
            .count();
        assert_eq!(spawned, 1, "exactly one spawn: {events:?}");
        let waiting = events.iter().any(|event| {
            matches!(&event.kind, EventKind::TaskStatus { message, .. } if message.starts_with("Waiting:"))
        });
        assert!(!waiting, "no Waiting line: {events:?}");
    }
}

#[test]
fn tick_defers_with_one_line_while_the_service_runs_and_serve_and_watch_refuse() {
    let fixture = Fixture::new("auto");
    // Stand in for the running service: hold the repository's engine lock from
    // this process, as `shprd serve` does, and name a claim.
    let dir = fixture.root.join(".shprd");
    std::fs::create_dir_all(&dir).expect("mkdir .shprd");
    let lock = std::fs::File::create(dir.join("engine.lock")).expect("create the lock");
    lock.lock().expect("hold the engine lock");
    std::fs::write(
        dir.join("engine.json"),
        format!("{{\"pid\":{},\"home\":\"x\"}}", std::process::id()),
    )
    .expect("write the claim");

    let output = fixture.run(&["tick", "--once"]);
    assert_eq!(output.status.code(), Some(0), "tick exits 0");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.trim_end(),
        "the service for this repository starts and lands tasks"
    );
    assert!(!stdout.contains("refused") && !stdout.contains("pid"));
    assert!(output.stderr.is_empty(), "tick prints nothing on stderr");

    for verb in ["serve", "watch"] {
        let output = fixture.run(&[verb]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{verb}: {stderr}");
        assert!(
            stderr.contains("refused") && stderr.contains("already running"),
            "{verb}: {stderr}"
        );
    }
    drop(lock);
}
