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
    /// The head of the integration branch after the landing.
    pub commit: String,
    /// The integration branch.
    pub branch: String,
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
    schedule(repo, landing, DEBOUNCE, Arc::new(spawn_hook));
}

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
