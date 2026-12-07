//! A real Antigravity (`agy`) worker session, run by hand at a milestone gate.
//!
//! ```text
//! SHPRD_AGY_LIVE_HOME=<a private home agy is signed in to> \
//!   cargo test -p shprd-agents --test agy_live -- --ignored --test-threads=1
//! ```
//!
//! It builds the worker launch from the shipped `data/harness/antigravity.toml`
//! with [`shprd_agents::adapter::launch`], starts it in a temp git repository
//! inside a private tmux server, and waits for the spec's `[ready]` line to show
//! on the pane. No turn is sent, so it costs no model call beyond the sign-in
//! check agy makes at startup.
//!
//! The session runs with a private `HOME`: the person's real `~/.gemini` is never
//! read. A fresh home is signed out and agy then shows its sign-in menu, not a
//! ready prompt, so the test needs `SHPRD_AGY_LIVE_HOME` to name a private home
//! the person has already signed in to (run `HOME=<dir> agy` once and sign in).
//! Without it the test fails and says so.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use shprd_agents::adapter::{Brief, Host, Pick, launch};
use shprd_agents::env::{EnvContext, Role};
use shprd_agents::harness::Harness;

/// How long agy gets to paint its ready prompt.
const TIMEOUT: Duration = Duration::from_secs(60);

/// A tmux call on this test's own server.
fn tmux(socket: &str, args: &[&str]) -> String {
    let out = Command::new("tmux")
        .args(["-L", socket])
        .args(args)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(out) => String::from_utf8_lossy(&out.stdout).into_owned(),
        Err(error) => panic!("tmux should run: {error}"),
    }
}

#[test]
#[ignore = "starts a real agy session; needs agy, tmux and a signed-in private home"]
fn a_real_agy_worker_session_reaches_its_ready_line() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/harness/antigravity.toml");
    let harness = match Harness::load(&path) {
        Ok(harness) => harness,
        Err(error) => panic!("antigravity should load: {error}"),
    };
    let live_home = std::env::var("SHPRD_AGY_LIVE_HOME").ok();
    let scratch = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(error) => panic!("a temp dir should be created: {error}"),
    };
    let repo = scratch.path().join("repo");
    let home = live_home
        .clone()
        .map_or_else(|| scratch.path().join("home"), Into::into);
    for dir in [&repo, &home] {
        if let Err(error) = std::fs::create_dir_all(dir) {
            panic!("{} should be created: {error}", dir.display());
        }
    }
    let real_home = std::env::var("HOME").unwrap_or_default();
    assert!(
        home.to_string_lossy() != real_home,
        "SHPRD_AGY_LIVE_HOME must be a private home, not the real one"
    );
    let init = Command::new("git")
        .arg("init")
        .arg("-q")
        .arg(&repo)
        .status();
    assert!(init.is_ok_and(|status| status.success()), "git init failed");

    let brief_file = scratch.path().join("brief.md");
    if let Err(error) = std::fs::write(&brief_file, "Reply with one word.") {
        panic!("the brief should be written: {error}");
    }
    let brief = Brief {
        text: "Reply with one word.".to_owned(),
        file: brief_file,
    };
    let pick = Pick {
        program: "antigravity".to_owned(),
        ..Pick::default()
    };
    let base_env: BTreeMap<String, String> = std::env::vars().collect();
    let ctx = EnvContext {
        actor: "live-test:antigravity".to_owned(),
        task: None,
        run: None,
        repo: repo.clone(),
        home: None,
        data: None,
        bin: None,
    };
    let launched = match launch(
        &harness,
        &pick,
        &brief,
        &Host {
            base_env: &base_env,
            role: Role::Worker,
            env: &ctx,
        },
    ) {
        Ok(launched) => launched,
        Err(error) => panic!("antigravity should launch: {error}"),
    };

    let socket = format!("shprd-agy-live-{}", std::process::id());
    let command = format!(
        "HOME='{}' {}",
        home.display(),
        launched
            .argv
            .iter()
            .map(|arg| format!("'{arg}'"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    tmux(
        &socket,
        &[
            "new-session",
            "-d",
            "-s",
            "agy",
            "-x",
            "120",
            "-y",
            "40",
            "-c",
            &repo.to_string_lossy(),
            &command,
        ],
    );
    let started = Instant::now();
    let mut pane = String::new();
    let mut ready = false;
    while started.elapsed() < TIMEOUT {
        pane = tmux(&socket, &["capture-pane", "-p", "-t", "agy"]);
        let lowered = pane.to_ascii_lowercase();
        if harness
            .ready_lines()
            .iter()
            .any(|line| lowered.contains(&line.to_ascii_lowercase()))
        {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    tmux(&socket, &["kill-server"]);
    let hint = if live_home.is_none() {
        " (no SHPRD_AGY_LIVE_HOME: a fresh home is signed out, so agy shows its sign-in menu)"
    } else {
        ""
    };
    assert!(
        ready,
        "agy never showed {:?}{hint}; the pane was:\n{pane}",
        harness.ready_lines()
    );
}

#[test]
#[ignore = "runs one real agy turn (a model call); needs agy and SHPRD_AGY_LIVE_HOME, a private signed-in home"]
fn a_real_agy_turn_is_read_back_by_the_transcript_reader() {
    use shprd_agents::transcript::{Role as Speaker, Transcript};
    let Ok(home) = std::env::var("SHPRD_AGY_LIVE_HOME") else {
        panic!("set SHPRD_AGY_LIVE_HOME to a private home agy is signed in to");
    };
    let work = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(error) => panic!("a temp dir should be created: {error}"),
    };
    let cwd = match std::fs::canonicalize(work.path()) {
        Ok(path) => path,
        Err(error) => panic!("the temp dir resolves: {error}"),
    };
    let settings = format!(r#"{{"trustedWorkspaces":["{}"]}}"#, cwd.display());
    let status = Command::new("agy")
        .current_dir(&cwd)
        .env("HOME", &home)
        .args(["-p", "Reply with the single word: hello"])
        .args(["--output-format", "stream-json", "--settings", &settings])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status();
    assert!(
        matches!(status, Ok(s) if s.success()),
        "agy ran: {status:?}"
    );
    let harness_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/harness/antigravity.toml");
    let harness = match Harness::load(&harness_path) {
        Ok(harness) => harness,
        Err(error) => panic!("antigravity should load: {error}"),
    };
    let Some(transcript) = Transcript::locate(harness.transcript(), Path::new(&home), &cwd) else {
        panic!("agy's record for {} was not found", cwd.display());
    };
    let page = match transcript.read("") {
        Ok(page) => page,
        Err(error) => panic!("the record reads: {error}"),
    };
    assert_eq!(page.messages[0].role, Speaker::User);
    assert!(page.messages[0].text.contains("Reply with the single word"));
    let reply = page.messages.last().map(|m| m.text.to_lowercase());
    assert!(reply.is_some_and(|r| r.contains("hello")));
}
