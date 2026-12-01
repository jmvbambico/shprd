//! SHP-115: the orchestrator's `shprd agent spawn` resolves the repository's
//! worker, not the person's global one.
//!
//! The command is run the way seq 766 was: `--as orchestrator`, the working
//! directory at the repository root and `$SHPRD_REPO` unset. With no program
//! installed the spawn stops at its pick, before any side effect, and the
//! refusal lists the agent strings it tried: those must be the repository's.

use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

mod support;

use support::isolate;

/// The binary under test, built by cargo for this integration test.
const BIN: &str = env!("CARGO_BIN_EXE_shprd");

/// Runs `shprd` with the isolation every verb here needs.
fn shprd(root: &Path, home: &Path, empty_bin: &Path, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(BIN);
    isolate(&mut command, home);
    command
        .args(args)
        .current_dir(root)
        .env("SHPRD_HOME", home)
        .env("PATH", empty_bin)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local").join("state"))
        .env("XDG_DATA_HOME", home.join(".local").join("share"))
        .env_remove("SHPRD_REPO")
        .env_remove("SHPRD_ACTOR");
    command
        .output()
        .unwrap_or_else(|err| panic!("running {BIN} {args:?}: {err}"))
}

#[test]
fn an_orchestrator_spawn_from_the_repo_root_uses_the_repos_worker() {
    let temp = TempDir::new().unwrap_or_else(|err| panic!("tempdir: {err}"));
    let root = temp.path().join("repo");
    let home = temp.path().join("home");
    let bin = temp.path().join("empty-bin");
    for dir in [&root, &home, &bin] {
        std::fs::create_dir_all(dir).unwrap_or_else(|err| panic!("mkdir: {err}"));
    }
    // A PATH holding git and nothing else: no agent program is installed.
    let real_git = String::from_utf8_lossy(
        &Command::new("which")
            .arg("git")
            .output()
            .unwrap_or_else(|err| panic!("which: {err}"))
            .stdout,
    )
    .trim()
    .to_string();
    if real_git.is_empty() {
        eprintln!("skipped: git is not on PATH");
        return;
    }
    std::os::unix::fs::symlink(&real_git, bin.join("git"))
        .unwrap_or_else(|err| panic!("symlink: {err}"));
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap_or_else(|err| panic!("git: {err}"));
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "shprd tests"]);
    git(&["config", "user.email", "tests@example.invalid"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("a.txt"), "a\n").unwrap_or_else(|err| panic!("write: {err}"));
    git(&["add", "--", "a.txt"]);
    git(&["commit", "-m", "seed"]);

    let config = home.join(".config").join("shprd");
    std::fs::create_dir_all(&config).unwrap_or_else(|err| panic!("mkdir: {err}"));
    std::fs::write(
        config.join("settings.toml"),
        "version = 1\n[roles.worker]\nagent = \"pi\"\nmodel = \"global-model\"\n\
         [repos.repo.roles.worker]\nagent = \"claude\"\nmodel = \"repo-model\"\n",
    )
    .unwrap_or_else(|err| panic!("write: {err}"));

    for args in [
        &[
            "--no-dagr",
            "run",
            "start",
            "--run-id",
            "r1",
            "--base",
            "main",
            "--integration",
            "integration/m1",
        ][..],
        &[
            "--no-dagr",
            "agent",
            "task",
            "add",
            "--id",
            "T1",
            "--title",
            "a task",
            "--scope",
            "a.txt",
            "--acceptance",
            "it works",
        ][..],
    ] {
        let out = shprd(&root, &home, &bin, args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let out = shprd(
        &root,
        &home,
        &bin,
        &[
            "--no-dagr",
            "--as",
            "orchestrator",
            "agent",
            "spawn",
            "--task",
            "T1",
        ],
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "no program is installed: {text}");
    assert!(
        text.contains("configured: claude/repo-model"),
        "the repo's worker is the one tried: {text}"
    );
    assert!(
        !text.contains("global-model") && !text.contains("pi/"),
        "the global worker must not be tried: {text}"
    );
}
