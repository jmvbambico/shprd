//! Runs the real `scripts/dev/self-update.sh` against a temp git repo with
//! stand-in cargo, rustup, npm and shprd on PATH: no build, install or service
//! restart happens. Unix only (it needs `sh`).
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/dev/self-update.sh")
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "shprd test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "shprd test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    work: PathBuf,
    commit: String,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        let bin = root.join("bin");
        fs::create_dir_all(repo.join("web")).unwrap();
        fs::create_dir_all(&bin).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        fs::write(
            repo.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"9.9.9\"\ncomponents = [\"rustfmt\"]\n",
        )
        .unwrap();
        fs::write(repo.join("web/package.json"), "{}").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let commit = git(&repo, &["rev-parse", "HEAD"]);
        // The script checks the commit against the fetched tip of the named
        // branch, so the repository has a remote carrying it.
        let origin = root.join("origin.git");
        git(
            &root,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);

        write_exec(&bin.join("npm"), "#!/bin/sh\nexit 0\n");
        write_exec(
            &bin.join("rustup"),
            &format!("#!/bin/sh\necho {}/cargo\n", bin.display()),
        );
        write_exec(
            &bin.join("cargo"),
            &format!(
                "#!/bin/sh\necho \"${{RUSTUP_TOOLCHAIN-unset}}\" >> {root}/cargo.env\n\
                 echo \"$SHPRD_VERSION\" >> {root}/cargo.version\n\
                 mkdir -p \"$CARGO_TARGET_DIR/release\"\n\
                 echo \"$@\" >> {root}/cargo.args\n\
                 for b in shprd shprd-tui; do\n\
                 printf '#!/bin/sh\\n# new\\n[ \"$1 $2\" = \"service restart\" ] && [ -e {root}/fail-restart ] && exit 1\\nexit 0\\n' > \"$CARGO_TARGET_DIR/release/$b\"\n\
                 chmod 755 \"$CARGO_TARGET_DIR/release/$b\"\n\
                 done\n",
                root = root.display()
            ),
        );
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        Fixture {
            _tmp: tmp,
            root,
            work,
            commit,
        }
    }

    fn run(&self, extra: &[(&str, &str)]) -> Output {
        let path = format!(
            "{}:{}",
            self.root.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = Command::new("sh");
        cmd.arg(script())
            .current_dir(self.root.join("repo"))
            .env("PATH", path)
            .env("HOME", &self.root)
            .env("SHPRD_REPO", self.root.join("repo"))
            .env("SHPRD_LANDED_COMMIT", &self.commit)
            .env("SHPRD_INTEGRATION_BRANCH", "main")
            .env("SHPRD_INSTALL_PATH", self.root.join("installed-shprd"))
            .env("SHPRD_UPDATE_WORK", &self.work)
            .env_remove("RUSTUP_TOOLCHAIN");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn a_stale_lock_file_does_not_block_and_cargo_gets_the_pinned_channel() {
    let f = Fixture::new();
    fs::write(f.work.join("lock"), "").unwrap();
    let out = f.run(&[
        ("SHPRD_UPDATE_LOCK_WAIT", "2"),
        ("SHPRD_UPDATE_LOCK_POLL", "1"),
    ]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("done: shprd runs"), "{}", text(&out));
    let seen = fs::read_to_string(f.root.join("cargo.env")).unwrap();
    assert_eq!(seen.trim(), "9.9.9");
    assert!(!f.work.join("lock").exists(), "the lock is released");
}

#[test]
fn a_lock_folder_without_a_pid_is_stale() {
    let f = Fixture::new();
    fs::create_dir(f.work.join("lock")).unwrap();
    let out = f.run(&[
        ("SHPRD_UPDATE_LOCK_WAIT", "2"),
        ("SHPRD_UPDATE_LOCK_POLL", "1"),
    ]);
    assert!(out.status.success(), "{}", text(&out));
}

#[test]
fn a_lock_folder_held_by_a_live_process_still_blocks() {
    let f = Fixture::new();
    let mut holder = Command::new("sleep").arg("30").spawn().unwrap();
    fs::create_dir(f.work.join("lock")).unwrap();
    fs::write(f.work.join("lock/pid"), holder.id().to_string()).unwrap();
    let out = f.run(&[
        ("SHPRD_UPDATE_LOCK_WAIT", "1"),
        ("SHPRD_UPDATE_LOCK_POLL", "1"),
    ]);
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert!(!out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("giving up"), "{}", text(&out));
    assert!(!f.root.join("cargo.env").exists(), "no build ran");
}

fn built_version(f: &Fixture) -> String {
    let out = f.run(&[]);
    assert!(out.status.success(), "{}", text(&out));
    fs::read_to_string(f.root.join("cargo.version"))
        .unwrap()
        .trim()
        .to_string()
}

#[test]
fn a_build_ahead_of_a_tag_reports_build_metadata_not_a_prerelease() {
    let f = Fixture::new();
    let repo = f.root.join("repo");
    git(&repo, &["tag", "v0.1.2"]);
    fs::write(repo.join("more.txt"), "x").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "ahead"]);
    git(&repo, &["push", "-q", "origin", "main"]);
    let short = git(&repo, &["rev-parse", "--short", "HEAD"]);
    let out = f.run(&[("SHPRD_LANDED_COMMIT", &git(&repo, &["rev-parse", "HEAD"]))]);
    assert!(out.status.success(), "{}", text(&out));
    let v = fs::read_to_string(f.root.join("cargo.version")).unwrap();
    assert_eq!(v.trim(), format!("0.1.2+1.g{short}"));
}

#[test]
fn a_build_on_an_exact_tag_reports_the_plain_version() {
    let f = Fixture::new();
    git(&f.root.join("repo"), &["tag", "v0.1.2"]);
    assert_eq!(built_version(&f), "0.1.2");
}

#[test]
fn a_build_with_no_tag_falls_back_to_a_zero_version_with_the_commit() {
    let f = Fixture::new();
    let short = git(&f.root.join("repo"), &["rev-parse", "--short", "HEAD"]);
    assert_eq!(built_version(&f), format!("0.0.0+g{short}"));
}

fn is_new(path: &Path) -> bool {
    fs::read_to_string(path).unwrap().contains("# new")
}

fn install_old(f: &Fixture, name: &str) -> PathBuf {
    let p = f.root.join(name);
    write_exec(&p, "#!/bin/sh\n# old\nexit 0\n");
    p
}

#[test]
fn both_binaries_are_built_in_one_call_and_installed_keeping_prev() {
    let f = Fixture::new();
    let bin = install_old(&f, "installed-shprd");
    let tui = install_old(&f, "shprd-tui");
    let out = f.run(&[]);
    assert!(out.status.success(), "{}", text(&out));
    let args = fs::read_to_string(f.root.join("cargo.args")).unwrap();
    assert_eq!(args.lines().count(), 1, "one cargo call: {args}");
    assert!(args.contains("-p shprd -p shprd-tui"), "{args}");
    assert!(is_new(&bin) && is_new(&tui));
    assert!(!is_new(&f.root.join("installed-shprd.prev")));
    assert!(!is_new(&f.root.join("shprd-tui.prev")));
}

#[test]
fn shprd_tui_is_installed_when_it_was_not_there_yet() {
    let f = Fixture::new();
    install_old(&f, "installed-shprd");
    let out = f.run(&[]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(is_new(&f.root.join("shprd-tui")));
    assert!(!f.root.join("shprd-tui.prev").exists());
}

#[test]
fn an_already_built_commit_exits_early_without_building() {
    let f = Fixture::new();
    fs::write(f.root.join("installed-shprd.commit"), &f.commit).unwrap();
    let out = f.run(&[]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("nothing to do"), "{}", text(&out));
    assert!(!f.root.join("cargo.args").exists());
}

#[test]
fn a_failed_restart_puts_both_previous_binaries_back() {
    let f = Fixture::new();
    let bin = install_old(&f, "installed-shprd");
    let tui = install_old(&f, "shprd-tui");
    fs::write(f.root.join("fail-restart"), "").unwrap();
    let out = f.run(&[]);
    assert!(!out.status.success(), "{}", text(&out));
    assert!(!is_new(&bin) && !is_new(&tui), "{}", text(&out));
    assert!(!f.root.join("installed-shprd.commit").exists());
}
