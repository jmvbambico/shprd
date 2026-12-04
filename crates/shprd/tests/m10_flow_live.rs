//! The M10 flow on the herdr TUI, against a private herdr server.
//!
//! `#[ignore]` because it starts a real `herdr server`, which the unit gate
//! must never do. This is the M12 gate's live check; run it by hand with
//!
//! ```text
//! cargo test -p shprd --test m10_flow_live -- --ignored --nocapture
//! ```
//!
//! It needs `herdr` on `PATH` (the test skips with one line when it is not, or
//! when `TMPDIR` is too long for a unix socket path). The flow it drives:
//!
//! 1. a run starts and a task is added, on a repository made here;
//! 2. the worker spawns as a tab in a herdr space (a plain `sh` stands in for
//!    the agent CLI, so no model is called);
//! 3. the worker's work is a commit in its worktree, handed in with
//!    `shprd agent report`;
//! 4. the review is requested and answered with a passing verdict;
//! 5. the service's own pass lands the task into the integration branch.
//!
//! After every step the test reads the board the way `shprd-tui` does (the
//! discovery files, `GET /api/state`, the view model) and draws the **real
//! panels** into a ratatui test backend, asserting on what a person would read
//! in the Tasks panel.
//!
//! Nothing real is reachable: `HOME`, `HERDR_SOCKET_PATH`, `SHPRD_HOME`,
//! `SHPRD_DATA_DIR` and the XDG directories all point into one fresh temporary
//! directory, every child goes through `isolate`, and the only agent CLI the
//! run can pick is a fake `sh` spec written here. The person's own herdr, state
//! and service are never touched.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use shprd_tui::app::App;
use shprd_tui::client::{Client, state_dir};
use shprd_tui::view::ViewModel;

#[path = "../../shprd-mux-herdr/tests/support/live_server.rs"]
mod live_server;

use live_server::LiveServer;
// One module per rule: `live_server` already carries the isolation rule.
use live_server::herdr_env::isolate;

/// The binary under test, built by cargo for this integration test.
const BIN: &str = env!("CARGO_BIN_EXE_shprd");

/// A child `shprd serve`, killed on drop so a failing test leaves nothing.
struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Everything the flow needs, rooted in one temp directory.
struct Rig<'a> {
    server: &'a LiveServer,
    repo: PathBuf,
    home: PathBuf,
    data: PathBuf,
    state: PathBuf,
}

impl Rig<'_> {
    /// The folder this repository's review packets live under.
    fn reviews(&self) -> PathBuf {
        shprd_git::worktree::Layout::from_settings(&self.home, &self.repo).reviews_root()
    }
    /// A `shprd` command pointed at this rig and nothing else.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BIN);
        isolate(&mut command, &self.home);
        command
            .args(["--repo", &self.repo.display().to_string()])
            .args(["--home", &self.home.display().to_string(), "--no-dagr"])
            .args(args)
            .env("HOME", &self.home)
            .env("SHPRD_HOME", &self.home)
            .env("SHPRD_DATA_DIR", &self.data)
            .env("XDG_STATE_HOME", &self.state)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local").join("share"))
            .env("HERDR_SOCKET_PATH", self.server.socket())
            .env("SHPRD_AGENT_READY_TIMEOUT_MS", "2000")
            .env_remove("SHPRD_ACTOR")
            .env_remove("SHPRD_REPO")
            .env_remove("SHPRD_BIN")
            .env_remove("SHPRD_TASK")
            .env_remove("GH_TOKEN");
        command
    }

    /// Runs the binary and asserts success, returning stdout.
    fn ok(&self, args: &[&str]) -> String {
        let output: Output = self.command(args).output().expect("the binary runs");
        assert!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    /// Draws the Tasks panel from the live service, as `shprd-tui` does, until
    /// `needle` shows (the service folds the log a moment after the CLI wrote it).
    fn panel_shows(&self, needle: &str) -> String {
        self.panel_shows_any(&[needle])
    }

    /// Like `panel_shows`, but any one of `needles` ends the wait.
    fn panel_shows_any(&self, needles: &[&str]) -> String {
        let dir = state_dir(&self.home, self.state.to_str());
        let client = Client::connect(&dir, Some(self.repo.display().to_string()))
            .expect("the TUI connects through the discovery files");
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut text = String::new();
        while Instant::now() < deadline {
            if let Ok(snapshot) = client.state() {
                let mut model = ViewModel::new();
                model.snapshot(snapshot, 1);
                let mut app = App::new();
                app.view = model.view().clone();
                let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
                terminal.draw(|frame| app.render(frame)).unwrap();
                text = terminal
                    .backend()
                    .buffer()
                    .content()
                    .chunks(110)
                    .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n");
                if needles.iter().any(|needle| text.contains(needle)) {
                    println!("--- Tasks panel, waiting for {needles:?} ---\n{text}");
                    return text;
                }
            }
            sleep(Duration::from_millis(250));
        }
        panic!("the panel never showed {needles:?}; last frame:\n{text}");
    }
}

/// Runs one `git` command in `dir`, returning its trimmed stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "shprd test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "shprd test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .expect("git must be installed");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A harness spec whose only agent CLI is `sh`, so no real CLI starts.
const SH_SPEC: &str = r#"id = "sh"
name = "Shell"
vendor = "openai"
verified_version = "1"
dry_patterns = []
[detect]
binary = "sh"
version_args = []
signin_hint = ""
signin_args = []
[launch]
interactive = ["sh"]
model_args = ["-m", "{model}"]
verified = false
[models]
[records]
kind = "jsonl"
location = "~/nowhere.jsonl"
errors = "none"
verified = true
[quota]
source = "none"
[skills]
home_dirs = []
project_dirs = []
"#;

#[test]
#[ignore = "starts a real herdr server; run by hand at the M12 gate"]
fn the_m10_flow_runs_on_herdr_and_shows_in_the_tui_panels() {
    // A skip is the machine's answer, not a failure.
    let Some(server) = LiveServer::start() else {
        return;
    };
    let root = server.home().to_path_buf();
    let rig = Rig {
        server: &server,
        repo: root.join("repo"),
        home: root.join("home"),
        data: root.join("data"),
        state: root.join("state"),
    };
    for dir in [&rig.repo, &rig.home, &rig.state, &rig.data.join("harness")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(rig.data.join("harness").join("sh.toml"), SH_SPEC).unwrap();

    // A repository with no remote: the task lands by a local merge.
    git(&rig.repo, &["init", "-q", "-b", "main"]);
    std::fs::write(rig.repo.join("a.txt"), "one\n").unwrap();
    std::fs::create_dir_all(rig.repo.join(".shprd")).unwrap();
    std::fs::write(
        rig.repo.join(".shprd/config.toml"),
        "[gates]\nworker = [\"true\"]\n\n[land]\nprotected = []\n",
    )
    .unwrap();
    {
        let dir = rig.home.join(".config").join("shprd");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.toml"),
            "version = 1\n\n[tasks]\nmerge = \"auto\"\n",
        )
        .unwrap();
    }
    git(&rig.repo, &["add", "--", "a.txt"]);
    git(&rig.repo, &["commit", "-q", "-m", "seed"]);
    git(&rig.repo, &["branch", "integration/m12"]);

    // The workspace shprd looks for, in the private herdr.
    let space = format!("shprd \u{b7} {}", "repo");
    server
        .herdr(&[
            "workspace",
            "create",
            "--label",
            &space,
            "--cwd",
            &rig.repo.display().to_string(),
            "--no-focus",
        ])
        .expect("the test makes its own workspace");

    // 1. A run starts. The service the TUI reads comes up later and does the
    // landing, as it would for a person.
    rig.ok(&[
        "run",
        "start",
        "--run-id",
        "r1",
        "--base",
        "main",
        "--integration",
        "integration/m12",
    ]);
    // 2. A task is added.
    rig.ok(&[
        "agent",
        "task",
        "add",
        "--id",
        "L1",
        "--title",
        "Live flow task",
        "--scope",
        "b.txt",
        "--acceptance",
        "b.txt exists",
    ]);

    // 3. A worker spawns: a tab in the herdr space, in the task's worktree. (The
    // service is started after this: a pass of its own would race this step.)
    let spawned = rig.ok(&["agent", "spawn", "--task", "L1", "--agent", "sh"]);
    assert!(spawned.contains("ok spawned L1"), "{spawned}");

    // 4a. The service the TUI reads comes up; the panel shows the worker.
    let mut serve = rig.command(&["serve", "--port", "0"]);
    let _service = Service(
        serve
            .env_remove("SHPRD_TICK_RECORD_ONLY")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the service starts"),
    );
    let record = state_dir(&rig.home, rig.state.to_str()).join("service.json");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !record.exists() && Instant::now() < deadline {
        sleep(Duration::from_millis(50));
    }
    assert!(
        record.exists(),
        "the service never wrote {}",
        record.display()
    );

    // The panel shows the working task.
    let panel = rig.panel_shows("Working");
    let snapshot =
        String::from_utf8_lossy(&server.herdr(&["api", "snapshot"]).unwrap().stdout).to_string();
    assert!(snapshot.contains("sh\u{b7}L1"), "no worker tab: {snapshot}");
    assert!(
        snapshot.contains(".shprd/wt"),
        "not in a worktree: {snapshot}"
    );

    assert!(panel.contains("L1"), "{panel}");

    // 4. The worker does its work and hands in, from its own worktree.
    let worktree = shprd_git_worktree(&rig);
    std::fs::write(worktree.join("b.txt"), "two\n").unwrap();
    git(&worktree, &["add", "--", "b.txt"]);
    git(&worktree, &["commit", "-q", "-m", "the task's work"]);
    let head = git(&worktree, &["rev-parse", "HEAD"]);
    rig.ok(&[
        "agent",
        "report",
        "--task",
        "L1",
        "--attempt",
        "1",
        "--status",
        "completed",
        "--summary",
        "added b.txt",
        "--check",
        "tests|cargo test|0",
        "--changed",
        "b.txt",
        "--commit",
        &head,
    ]);

    // 5. The review runs: a request, then the reviewer's empty findings and the
    // engine's verdict. (A real reviewer is a model; the live test stands in.)
    // The hand-in is visible first: the task waits on its gates, no verdict yet.
    let panel = rig.panel_shows_any(&["Running its gates", "In review"]);
    assert!(panel.contains("L1"), "{panel}");
    review_request(&rig, "L1");
    // The pending review is visible: nothing lands without a verdict.
    let panel = rig.panel_shows("In review");
    assert!(panel.contains("L1"), "{panel}");
    review_verdict(&rig, "L1");
    // The passed review is visible (or the landing already followed it).
    let panel = rig.panel_shows_any(&["Reviewed", "Done"]);
    assert!(panel.contains("L1"), "{panel}");

    // 6. Under `merge = "auto"` the service's own pass lands it into the
    // integration branch (a passed review is the only gate left); the panel
    // says Done. The pass may be quicker than the poll, so Ready is not asserted.
    let deadline = Instant::now() + Duration::from_secs(20);
    let landed = loop {
        let shown = Command::new("git")
            .args(["show", "integration/m12:b.txt"])
            .current_dir(&rig.repo)
            .output()
            .expect("git runs");
        if shown.status.success() || Instant::now() > deadline {
            break String::from_utf8_lossy(&shown.stdout).trim().to_string();
        }
        sleep(Duration::from_millis(250));
    };
    assert_eq!(
        landed, "two",
        "the task's file is on the integration branch"
    );
    let panel = rig.panel_shows("Done");
    assert!(panel.contains("L1"), "{panel}");
}

/// The worktree the spawn cut for `L1`, found the way the layout names it.
fn shprd_git_worktree(rig: &Rig<'_>) -> PathBuf {
    let layout = shprd_git::worktree::Layout::default_for_home(&rig.home);
    let path = layout.path("repo", "r1", "L1");
    assert!(path.exists(), "no worktree at {}", path.display());
    path
}

/// Requests the review of `task`'s first attempt.
fn review_request(rig: &Rig<'_>, task: &str) {
    use shprd_core::event::{Actor, Event, EventKind};
    let path = rig.repo.join(".shprd").join("events.jsonl");
    let text = std::fs::read_to_string(&path).expect("read the log");
    let seq = text.lines().count() as u64 + 1;
    let event = Event {
        seq,
        at_ms: 1_700_000_000_000 + seq,
        actor: Actor::Human,
        kind: EventKind::ReviewRequested {
            task: task.to_string(),
            attempt: 1,
            reviewer: "c1".to_string(),
            degraded: false,
            note: None,
            head: None,
        },
    };
    let line = serde_json::to_string(&event).expect("serialize the request");
    std::fs::write(&path, format!("{text}{line}\n")).expect("append the request");
}

/// Records the reviewer's empty findings and the engine's verdict on them.
fn review_verdict(rig: &Rig<'_>, task: &str) {
    let packet = rig.reviews().join("r1").join(format!("{task}-a1"));
    std::fs::create_dir_all(&packet).expect("mkdir the packet");
    std::fs::write(packet.join("findings.json"), "[]").expect("write the findings");
    rig.ok(&[
        "--as",
        "engine",
        "agent",
        "review-verdict",
        "--task",
        task,
        "--attempt",
        "1",
    ]);
}
