//! The repository's own `after_land` hook.
//!
//! A repository may commit `.shprd/config.toml` with
//!
//! ```toml
//! [hooks]
//! after_land = "scripts/after-land.sh"
//! ```
//!
//! After a task lands on the run's integration branch the engine runs that
//! command, detached, in the repository root. Several landings inside the
//! debounce window run it once, after the last, with that landing's values:
//!
//! - `SHPRD_LANDED_TASK`: the task that landed last,
//! - `SHPRD_LANDED_COMMIT`: the integration branch's head after it,
//! - `SHPRD_INTEGRATION_BRANCH`: the branch it landed on,
//! - `SHPRD_REPO`: the repository root.
//!
//! The command comes from the repository's committed file only
//! ([`shprd_core::config::repo_hooks`]); no user or per-person layer can add
//! one, because cloning a repository is the consent to its hook. It is not a
//! setting and never shows in Settings.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// How long the engine waits after a landing for another one before it runs the
/// hook, so a burst of landings runs it once.
pub const DEBOUNCE: Duration = Duration::from_secs(30);

/// One landing, as the hook is told about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landing {
    /// The task that landed.
    pub task: String,
    /// The head of the integration branch after the landing: for a pull request
    /// merged outside shprd, the fetched tip of the branch it landed on.
    pub commit: String,
    /// The integration branch.
    pub branch: String,
}

/// The commit a task that was merged outside shprd actually landed as: the
/// fetched tip of the branch it was merged into, never the task's own head.
///
/// A pull request merged on the forge lands as a merge commit (or a squash)
/// that the task's head is not, and the head may sit on a stale base. The
/// hook builds whatever commit it is given, so it must be given the base
/// branch's tip as the forge now has it. The branch is fetched from `origin`
/// first; only when there is no remote is the local branch read. `None` when the
/// fetch fails or the branch cannot be resolved, in which case no hook should run.
pub fn base_tip(repo: &Path, branch: &str) -> Option<String> {
    let git = |args: &[&str]| -> Option<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8(out.stdout).ok()?.trim().to_string();
        (!text.is_empty()).then_some(text)
    };
    let remote_ref = format!("refs/remotes/origin/{branch}");
    let fetched = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "fetch",
            "--quiet",
            "origin",
            &format!("+refs/heads/{branch}:{remote_ref}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if fetched {
        return git(&["rev-parse", "--verify", &format!("{remote_ref}^{{commit}}")]);
    }
    // A failed fetch against a remote must never fall back to a local branch
    // that may sit behind the merge. Only a repository with no `origin` at
    // all reads its local branch.
    if git(&["remote", "get-url", "origin"]).is_some() {
        return None;
    }
    git(&[
        "rev-parse",
        "--verify",
        &format!("refs/heads/{branch}^{{commit}}"),
    ])
}

/// The landing the hook is told about, for any way a task landed: shprd's own
/// squash, merge or rebase, or a merge made outside shprd. Its commit is the
/// fetched tip of `branch` after the landing (the squash or merge commit), never
/// the task's own head, which can be on no branch of the remote. `None` when the
/// tip cannot be read, in which case no hook should run.
pub fn landing_after(repo: &Path, task: &str, branch: &str) -> Option<Landing> {
    Some(Landing {
        task: task.to_string(),
        commit: base_tip(repo, branch)?,
        branch: branch.to_string(),
    })
}

/// What runs a hook once its debounce window ends: the repository root, the
/// command, the last landing.
pub type Runner = Arc<dyn Fn(&Path, &str, &Landing) + Send + Sync>;

/// Where the hook's output goes, set once by the service.
static LOG_FILE: OnceLock<PathBuf> = OnceLock::new();

/// The latest landing waiting out its window, per repository, with a counter
/// that tells a timer whether a newer landing replaced it.
static PENDING: OnceLock<Mutex<HashMap<PathBuf, (u64, Landing)>>> = OnceLock::new();

fn pending() -> &'static Mutex<HashMap<PathBuf, (u64, Landing)>> {
    PENDING.get_or_init(Default::default)
}

/// Names the file the hook's output is appended to. The service calls it once.
pub fn install(log_file: PathBuf) {
    let _ = LOG_FILE.set(log_file);
}

/// Records that `landing` reached the integration branch of the repository at
/// `repo`. Does nothing, and costs one small file read, where the repository
/// commits no hook.
pub fn landed(repo: &Path, landing: Landing) {
    let window = match DEBOUNCE_OVERRIDE_MS.load(std::sync::atomic::Ordering::Relaxed) {
        u64::MAX => DEBOUNCE,
        ms => Duration::from_millis(ms),
    };
    schedule(repo, landing, window, Arc::new(spawn_hook));
}

/// Replaces the debounce window of [`landed`] for this process, so a test that
/// drives a whole pass sees the hook run without waiting out the real window.
#[doc(hidden)]
pub fn set_debounce_for_test(window: Duration) {
    let ms = u64::try_from(window.as_millis()).unwrap_or(u64::MAX - 1);
    DEBOUNCE_OVERRIDE_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
}

/// The window [`set_debounce_for_test`] set; `u64::MAX` means the real one.
static DEBOUNCE_OVERRIDE_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

/// Like [`landed`], but runs the hook at once instead of after the debounce.
///
/// For a landing recorded by a short-lived CLI process: a timer thread would die
/// with the process, so the hook starts now, detached in its own process group.
/// The debounce is skipped there, so two CLI landings in a burst run it twice.
pub fn landed_now(repo: &Path, landing: Landing) {
    match shprd_core::config::repo_hooks(repo) {
        Ok(hooks) => {
            if let Some(command) = hooks.after_land {
                spawn_hook(repo, &command, &landing);
            }
        }
        Err(why) => {
            tracing::warn!(%why, "the repository's hooks could not be read; no after_land hook runs");
        }
    }
}

/// [`landed`] with the window and the effect named, for tests.
pub fn schedule(repo: &Path, landing: Landing, debounce: Duration, run: Runner) {
    let command = match shprd_core::config::repo_hooks(repo) {
        Ok(hooks) => match hooks.after_land {
            Some(command) => command,
            None => return,
        },
        Err(why) => {
            tracing::warn!(%why, "the repository's hooks could not be read; no after_land hook runs");
            return;
        }
    };
    let key = repo.to_path_buf();
    let generation = {
        let Ok(mut map) = pending().lock() else {
            return;
        };
        let generation = map.get(&key).map_or(1, |(n, _)| n + 1);
        map.insert(key.clone(), (generation, landing));
        generation
    };
    std::thread::spawn(move || {
        std::thread::sleep(debounce);
        let last = {
            let Ok(mut map) = pending().lock() else {
                return;
            };
            match map.get(&key) {
                Some((n, _)) if *n == generation => map.remove(&key).map(|(_, landing)| landing),
                _ => None,
            }
        };
        if let Some(landing) = last {
            run(&key, &command, &landing);
        }
    });
}

/// Starts `command` in `repo`, detached, with the landing's environment, and
/// logs how it ended.
pub fn spawn_hook(repo: &Path, command: &str, landing: &Landing) {
    use std::os::unix::process::CommandExt;

    let log = LOG_FILE.get().and_then(|path| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()
    });
    let err_log = log.as_ref().and_then(|file| file.try_clone().ok());
    let (out, err) = match (log, err_log) {
        (Some(out), Some(err)) => (Stdio::from(out), Stdio::from(err)),
        _ => (Stdio::null(), Stdio::null()),
    };
    let mut child = match Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .current_dir(repo)
        .env("SHPRD_LANDED_TASK", &landing.task)
        .env("SHPRD_LANDED_COMMIT", &landing.commit)
        .env("SHPRD_INTEGRATION_BRANCH", &landing.branch)
        .env("SHPRD_REPO", repo)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        // Its own process group, so a hook that restarts the service outlives it.
        .process_group(0)
        .spawn()
    {
        Ok(child) => child,
        Err(why) => {
            tracing::warn!(%why, command, "the after_land hook did not start");
            return;
        }
    };
    tracing::info!(task = %landing.task, command, pid = child.id(), "the after_land hook started");
    let (task, command) = (landing.task.clone(), command.to_owned());
    std::thread::spawn(move || match child.wait() {
        Ok(status) => tracing::info!(%task, %command, %status, "the after_land hook ended"),
        Err(why) => {
            tracing::warn!(%task, %command, %why, "the after_land hook could not be waited on")
        }
    });
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn repo_with(config: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".shprd")).unwrap();
        std::fs::write(dir.path().join(".shprd").join("config.toml"), config).unwrap();
        dir
    }

    fn landing(task: &str) -> Landing {
        Landing {
            task: task.into(),
            commit: format!("sha-{task}"),
            branch: "integration/m1".into(),
        }
    }

    fn wait_for(path: &Path) -> String {
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(path)
                && text.ends_with('\n')
            {
                return text;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{} never appeared", path.display());
    }

    #[test]
    fn several_landings_in_one_window_run_the_hook_once_with_the_last() {
        let repo = repo_with("[hooks]\nafter_land = 'true'\n");
        let runs: Arc<Mutex<Vec<Landing>>> = Arc::default();
        let seen = Arc::clone(&runs);
        let run: Runner = Arc::new(move |_, command, landing| {
            assert_eq!(command, "true");
            seen.lock().unwrap().push(landing.clone());
        });
        let window = Duration::from_millis(400);
        for task in ["A-1", "A-2", "A-3"] {
            schedule(repo.path(), landing(task), window, Arc::clone(&run));
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(*runs.lock().unwrap(), vec![landing("A-3")]);
        // A landing after the window is a new run.
        schedule(repo.path(), landing("A-4"), window, Arc::clone(&run));
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(runs.lock().unwrap().len(), 2);
    }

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

    #[test]
    fn base_tip_is_the_fetched_remote_tip_not_the_stale_local_one() {
        let root = tempfile::tempdir().unwrap();
        let origin = root.path().join("origin.git");
        let work = root.path().join("work");
        let other = root.path().join("other");
        git(
            root.path(),
            &[
                "init",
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
        git(&work, &["commit", "--allow-empty", "-m", "one"]);
        git(&work, &["push", "-q", "origin", "HEAD:integration/m2"]);
        let stale = git(&work, &["rev-parse", "HEAD"]);
        // The forge merges a pull request: origin moves on, the clone does not.
        git(
            root.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        git(
            &other,
            &["commit", "--allow-empty", "-m", "merge of the pull request"],
        );
        git(&other, &["push", "-q", "origin", "HEAD:integration/m2"]);
        let merged = git(&other, &["rev-parse", "HEAD"]);
        assert_ne!(stale, merged);
        assert_eq!(
            base_tip(&work, "integration/m2").as_deref(),
            Some(merged.as_str())
        );
        assert_eq!(base_tip(&work, "integration/nope"), None);
        // A failed fetch must not fall back to the stale local branch.
        git(
            &work,
            &["remote", "set-url", "origin", "/nonexistent/origin.git"],
        );
        assert_eq!(base_tip(&work, "integration/m2"), None);
        // With no remote at all, the local branch is read.
        git(&work, &["remote", "remove", "origin"]);
        assert_eq!(
            base_tip(&work, "integration/m2").as_deref(),
            Some(stale.as_str())
        );
    }

    #[test]
    fn a_squash_landing_through_shprds_own_accept_gives_the_hook_the_squash_commit() {
        // shprd squash-merges the task's pull request on the forge: the base
        // gains one new commit, and the task's head (551ab0e5 in SHP-8) is on
        // no branch of the remote. The hook must get the squash commit.
        let root = tempfile::tempdir().unwrap();
        let origin = root.path().join("origin.git");
        let work = root.path().join("work");
        let forge = root.path().join("forge");
        git(
            root.path(),
            &["init", "--bare", "-b", "main", origin.to_str().unwrap()],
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
        git(&work, &["commit", "--allow-empty", "-m", "base"]);
        git(&work, &["push", "-q", "origin", "HEAD:main"]);
        git(&work, &["checkout", "-q", "-b", "task"]);
        git(&work, &["commit", "--allow-empty", "-m", "task work"]);
        let head = git(&work, &["rev-parse", "HEAD"]);
        git(
            root.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                forge.to_str().unwrap(),
            ],
        );
        git(
            &forge,
            &["commit", "--allow-empty", "-m", "squash of task (#1)"],
        );
        git(&forge, &["push", "-q", "origin", "HEAD:main"]);
        let squash = git(&forge, &["rev-parse", "HEAD"]);
        assert_ne!(head, squash);
        let landing = landing_after(&work, "A-1", "main").unwrap();
        assert_eq!(landing.commit, squash, "the squash commit, not {head}");
        assert_eq!(landing.branch, "main");
        assert_eq!(landing.task, "A-1");
        assert_eq!(landing_after(&work, "A-1", "nope"), None);
    }

    #[test]
    fn no_hook_in_the_file_starts_nothing() {
        let repo = repo_with("[gates]\nworker = []\n");
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        let run: Runner = Arc::new(move |_, _, _| {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        schedule(repo.path(), landing("A-1"), Duration::from_millis(10), run);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_hook_runs_in_the_repository_root_with_the_landing_in_its_environment() {
        let out = tempfile::tempdir().unwrap();
        let file = out.path().join("env.txt");
        let repo = repo_with("");
        spawn_hook(
            repo.path(),
            &format!(
                "echo \"$SHPRD_LANDED_TASK $SHPRD_LANDED_COMMIT $SHPRD_INTEGRATION_BRANCH $SHPRD_REPO $(pwd -P)\" > {}",
                file.display()
            ),
            &landing("A-9"),
        );
        let text = wait_for(&file);
        let root = repo.path().canonicalize().unwrap();
        let want = format!(
            "A-9 sha-A-9 integration/m1 {} {}\n",
            repo.path().display(),
            root.display()
        );
        assert_eq!(text, want);
    }
}
