//! `tasks.check_command`: shprd runs the repository's checks itself when a
//! worker hands in. A pass records each command; a failure refuses the hand-in
//! with the output; with no command set the worker's own `--check` is judged.

#![allow(clippy::expect_used)]

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

mod support;

use support::isolate;

/// The binary under test, built by cargo for this integration test.
const BIN: &str = env!("CARGO_BIN_EXE_shprd");

/// Runs the binary with `--repo <root>` and the given arguments.
fn run(root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(BIN);
    isolate(&mut command, root);
    match command
        .arg("--repo")
        .arg(root)
        .args(args)
        .env_remove("SHPRD_ACTOR")
        .output()
    {
        Ok(output) => output,
        Err(err) => panic!("running {BIN} failed: {err}"),
    }
}

/// Runs a git command in `root`, panicking when it fails.
fn git(root: &Path, args: &[&str]) {
    match Command::new("git").arg("-C").arg(root).args(args).output() {
        Ok(out) if out.status.success() => {}
        Ok(out) => panic!("git {args:?}: {}", String::from_utf8_lossy(&out.stderr)),
        Err(err) => panic!("git {args:?}: {err}"),
    }
}

/// A repo with one task whose first attempt sits in a real worktree folder,
/// and the person's settings file holding `settings` (empty writes none).
fn fixture(settings: &str) -> (TempDir, TempDir) {
    let dir = TempDir::new().expect("tempdir");
    let wt = TempDir::new().expect("worktree dir");
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("seed.txt"), "ok").expect("seed");
    git(root, &["add", "seed.txt"]);
    git(
        root,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "-m",
            "seed",
        ],
    );
    if !settings.is_empty() {
        let dir = root.join(".config").join("shprd");
        std::fs::create_dir_all(&dir).expect("config dir");
        std::fs::write(dir.join("settings.toml"), settings).expect("settings");
    }
    git(wt.path(), &["init", "-q", "-b", "main"]);
    let wt_path = wt.path().display().to_string();
    for args in [
        vec![
            "run",
            "start",
            "--run-id",
            "t1",
            "--base",
            "main",
            "--integration",
            "integration/m1",
        ],
        vec![
            "agent",
            "task",
            "add",
            "--id",
            "T1",
            "--title",
            "a task",
            "--scope",
            "crates/shprd",
            "--acceptance",
            "it works",
        ],
        vec![
            "agent",
            "spawn",
            "--record-only",
            "--task",
            "T1",
            "--attempt",
            "1",
            "--agent",
            "w1",
            "--worktree",
            &wt_path,
            "--branch",
            "feature/x",
        ],
    ] {
        let out = run(root, &args);
        assert!(out.status.success(), "{args:?}: {out:?}");
    }
    (dir, wt)
}

/// A hand-in with the given extra arguments.
fn report(root: &Path, extra: &[&str]) -> Output {
    let mut args = vec![
        "agent",
        "report",
        "--task",
        "T1",
        "--attempt",
        "1",
        "--status",
        "completed",
        "--summary",
        "the menu opens",
    ];
    args.extend_from_slice(extra);
    run(root, &args)
}

/// The events log text.
fn log(root: &Path) -> String {
    std::fs::read_to_string(root.join(".shprd").join("events.jsonl")).unwrap_or_default()
}

#[test]
fn a_passing_check_command_is_recorded_without_a_check_flag() {
    let (dir, _wt) =
        fixture("version = 1\n[tasks]\ncheck_command = \"echo engine-ran-ok\\ntrue\"\n");
    let out = report(dir.path(), &[]);
    assert!(out.status.success(), "{out:?}");
    let log = log(dir.path());
    assert!(log.contains("echo engine-ran-ok"), "{log}");
    assert!(
        log.contains("engine-ran-ok\\n") || log.contains("\"output_tail\":\"engine-ran-ok"),
        "{log}"
    );
}

#[test]
fn a_failing_check_command_refuses_the_hand_in_with_its_output() {
    let (dir, _wt) =
        fixture("version = 1\n[tasks]\ncheck_command = \"echo BOOM-OUTPUT; exit 3\"\n");
    let out = report(dir.path(), &["--check", "tests|cargo test|0"]);
    assert!(
        !out.status.success(),
        "a failing check must refuse: {out:?}"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("BOOM-OUTPUT") && err.contains("exit 3"),
        "{err}"
    );
    let log = log(dir.path());
    assert!(!log.contains("\"reported\""), "no hand-in was recorded");
    // The failed run itself is in the log: command, exit code and output.
    assert!(log.contains("checks_failed"), "{log}");
    assert!(log.contains("echo BOOM-OUTPUT; exit 3"), "{log}");
    assert!(log.contains("\"exit_code\":3"), "{log}");
    assert!(log.contains("BOOM-OUTPUT"), "{log}");
}

#[test]
fn no_check_command_judges_the_workers_check_flag() {
    let (dir, _wt) = fixture("");
    let refused = report(dir.path(), &[]);
    assert!(
        !refused.status.success(),
        "no checks at all is refused: {refused:?}"
    );
    let ok = report(dir.path(), &["--check", "tests|cargo test|0"]);
    assert!(ok.status.success(), "{ok:?}");
}

#[test]
fn a_failing_check_refuses_even_when_it_is_old_breakage() {
    let (dir, _wt) =
        fixture("version = 1\n[tasks]\ncheck_command = \"echo OLD-BREAKAGE; exit 2\"\n");
    let out = report(dir.path(), &[]);
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("OLD-BREAKAGE"));
    assert!(!log(dir.path()).contains("\"reported\""));
}

#[test]
fn a_missing_worktree_refuses_instead_of_running_elsewhere() {
    let (dir, wt) = fixture("version = 1\n[tasks]\ncheck_command = \"true\"\n");
    let gone = wt.path().to_path_buf();
    drop(wt); // removes the attempt's worktree folder
    assert!(!gone.exists());
    let out = report(dir.path(), &["--check", "tests|cargo test|0"]);
    assert!(!out.status.success(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no worktree on disk"), "{err}");
    assert!(!log(dir.path()).contains("\"reported\""));
}
