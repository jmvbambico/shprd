//! The self-update hook's ancestry guard, run against temp repositories.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A clone whose `origin` has `integration/m2` at `tip`, plus a stale task
/// commit built on `old`, which `tip` does not contain.
struct Fixture {
    _root: tempfile::TempDir,
    work: std::path::PathBuf,
    home: std::path::PathBuf,
    old: String,
    tip: String,
    stale: String,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let origin = root.path().join("origin.git");
    let work = root.path().join("work");
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    git(
        root.path(),
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "integration/m2",
            origin.to_str().unwrap(),
        ],
    );
    git(
        root.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    git(&work, &["commit", "--allow-empty", "-m", "old"]);
    let old = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "-q", "origin", "HEAD:integration/m2"]);
    // The task branch is cut from `old`; the integration branch moves on.
    git(&work, &["checkout", "-q", "-b", "task"]);
    git(&work, &["commit", "--allow-empty", "-m", "task"]);
    let stale = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["checkout", "-q", "integration/m2"]);
    git(&work, &["commit", "--allow-empty", "-m", "newer"]);
    let tip = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "-q", "origin", "HEAD:integration/m2"]);
    Fixture {
        _root: root,
        work,
        home,
        old,
        tip,
        stale,
    }
}

/// Runs the script for `commit`; answers (exit success, its output).
fn run(f: &Fixture, commit: &str, built: Option<&str>) -> (bool, String) {
    run_on(f, commit, built, Some("integration/m2"))
}

/// Like [`run`], with the integration branch the hook names (or none).
fn run_on(f: &Fixture, commit: &str, built: Option<&str>, branch: Option<&str>) -> (bool, String) {
    let bin = f.home.join("bin").join("shprd");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    if let Some(built) = built {
        std::fs::write(f.home.join("bin").join("shprd.commit"), built).unwrap();
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/dev/self-update.sh");
    let out = Command::new("sh")
        .arg(script)
        .current_dir(&f.work)
        .env("HOME", &f.home)
        .env("SHPRD_REPO", &f.work)
        .env("SHPRD_LANDED_COMMIT", commit)
        .env_remove("SHPRD_INTEGRATION_BRANCH")
        .envs(branch.map(|b| ("SHPRD_INTEGRATION_BRANCH", b)))
        .env("SHPRD_INSTALL_PATH", &bin)
        .env("SHPRD_UPDATE_WORK", f.home.join("work"))
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

#[test]
fn a_commit_that_is_not_behind_the_integration_tip_is_refused() {
    let f = fixture();
    let (ok, text) = run(&f, &f.stale, None);
    assert!(!ok, "{text}");
    assert!(text.contains("refusing to install"), "{text}");
    assert!(text.contains(&f.tip), "{text}");
    assert!(!f.home.join("bin").join("shprd").exists());
}

#[test]
fn the_tip_and_its_ancestors_pass_the_guard() {
    let f = fixture();
    // "already built" is the first thing after the guard, so a pass is a clean exit.
    for commit in [&f.tip, &f.old] {
        let (ok, text) = run(&f, commit, Some(commit));
        assert!(ok, "{text}");
        assert!(text.contains("already built"), "{text}");
    }
}

#[test]
fn a_failed_fetch_refuses_even_a_commit_behind_the_cached_tip() {
    let f = fixture();
    // A cached remote-tracking tip exists (the fixture pushed); break origin so
    // the fetch fails. The cached ref must not be trusted.
    git(
        &f.work,
        &["remote", "set-url", "origin", "/nonexistent/origin.git"],
    );
    let (ok, text) = run(&f, &f.old, Some(&f.old));
    assert!(!ok, "{text}");
    assert!(text.contains("refusing to install"), "{text}");
    assert!(text.contains("fetch"), "{text}");
}

#[test]
fn a_commit_that_is_only_on_a_task_branch_pushed_to_the_remote_is_refused() {
    let f = fixture();
    // The task branch reaches `origin` (as a pull request's head does), but the
    // base was squash-merged: the head is on a branch, just not the base's.
    git(
        &f.work,
        &[
            "push",
            "-q",
            "origin",
            &format!("{}:refs/heads/task", f.stale),
        ],
    );
    let (ok, text) = run(&f, &f.stale, None);
    assert!(!ok, "{text}");
    assert!(text.contains("not the tip of integration/m2"), "{text}");
}

#[test]
fn no_named_branch_refuses_instead_of_skipping_the_guard() {
    let f = fixture();
    let (ok, text) = run_on(&f, &f.stale, None, None);
    assert!(!ok, "{text}");
    assert!(text.contains("refusing to install"), "{text}");
}
