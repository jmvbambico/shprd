//! The run's exclusive integration lock, shared by every verb that writes the
//! integration worktree or judges it.
//!
//! `integrate` cherry-picks onto the branch, `sync` merges the base into it,
//! `gate` reads its head and runs commands in it, `land` reads the head it
//! pushes, `approve` reads the head it stamps an approval on, and
//! `janitor --apply` deletes the branches and worktrees the others read. Any
//! two of those at once race over one worktree and one index, and a reader can
//! see a half-merged tree as if it were a result. So they all take this lock:
//! one run, one writer, at a time. A dry run - `janitor` without `--apply`,
//! `status`, `brief` - writes nothing and judges nothing, so it takes none.
//!
//! The lock's file and its name live in [`shprd_git::integrate`], because the
//! service's idle sweep takes the same one: a sweep that detached `HEAD` under a
//! landing holding this lock would land the work on a detached head. One
//! definition, so a verb and the sweep can never wait on two different files.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::ctx::{CliError, resolve_layout};

/// One run's exclusive integration lock, released when it is dropped.
///
/// The lock is an advisory `flock` on a file under `<home>/.shprd/locks`, so it
/// is held by this process and not by a stray directory or pid file: the OS
/// drops it when the process exits, however it exits.
pub struct RunLock {
    /// The lock [`shprd_git::integrate`] took. Closing its file releases it.
    _held: shprd_git::integrate::RunLock,
}

/// Takes the run's integration lock for `repo`, which is part of its name.
///
/// Two repositories one service serves can share a name and a run id, and would
/// then wait on one lock over two different worktrees. The lock's folder carries
/// the repository key a brief and a review packet carry too.
///
/// # Errors
///
/// Fails when the lock file cannot be opened or locked.
pub fn lock_run_in(
    home: &Path,
    repo: &Path,
    repo_name: &str,
    run: &str,
) -> Result<RunLock, CliError> {
    let layout = resolve_layout(Some(home), repo)?;
    let path = shprd_git::integrate::lock_path_for(&layout, repo_name, run);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))
            .map_err(CliError::other)?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))
        .map_err(CliError::other)?;
    shprd_git::integrate::lock_within(&file, shprd_git::integrate::LOCK_WAIT)
        .with_context(|| format!("locking {}", path.display()))
        .map_err(CliError::other)?;
    Ok(RunLock {
        _held: shprd_git::integrate::RunLock::from_locked(file),
    })
}

/// The run's start lock: held from the cap check to the recorded attempt,
/// except across the worker's readiness wait ([`StartLock::released`]).
pub struct StartLock {
    /// The open file the advisory lock sits on.
    file: std::fs::File,
    /// Where the run's pending-start reservations live.
    pending: PathBuf,
}

impl Drop for StartLock {
    /// Unlocks explicitly, as [`shprd_git::integrate::RunLock`] does.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// A start in flight: the slot (and the task) it took, held while the start
/// lock is let go across the readiness wait. Dropping it frees both.
pub struct Reservation {
    file: std::fs::File,
    path: PathBuf,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = self.file.unlock();
    }
}

impl StartLock {
    /// Runs `wait` with the start lock let go, then takes it back.
    ///
    /// For the readiness wait, which can last a minute: a start that only
    /// waits must not hold up every other start of the run (NS30). The caller
    /// holds a [`Reservation`] meanwhile, so the freed slot cannot be taken.
    ///
    /// # Errors
    ///
    /// Fails when the lock cannot be taken back.
    pub fn released<T>(&self, wait: impl FnOnce() -> T) -> Result<T, CliError> {
        let _ = self.file.unlock();
        let out = wait();
        shprd_git::integrate::lock_within(&self.file, shprd_git::integrate::LOCK_WAIT)
            .context("locking the start lock again")
            .map_err(CliError::other)?;
        Ok(out)
    }

    /// Reserves a slot for `task`'s start. `None` when a start of the same task
    /// is already in flight. The caller must hold the start lock.
    ///
    /// # Errors
    ///
    /// Fails when the reservation file cannot be made or locked.
    pub fn reserve(&self, task: &str) -> Result<Option<Reservation>, CliError> {
        std::fs::create_dir_all(&self.pending)
            .with_context(|| format!("creating {}", self.pending.display()))
            .map_err(CliError::other)?;
        let path = self.pending.join(task);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))
            .map_err(CliError::other)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Reservation { file, path })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(err)) => Err(CliError::other(err)),
        }
    }
}

/// How many starts other than `task`'s are in flight for this run.
///
/// A reservation is a file locked by the process that made it, so one left by
/// a process that died holds nothing and is not counted.
pub fn pending_starts(home: &Path, repo: &Path, repo_name: &str, run: &str, task: &str) -> usize {
    let Ok(layout) = resolve_layout(Some(home), repo) else {
        return 0;
    };
    let dir = pending_dir(&layout, repo_name, run);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy() != task)
        .filter(|entry| {
            let Ok(file) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(entry.path())
            else {
                return false;
            };
            match file.try_lock() {
                Ok(()) => {
                    let _ = file.unlock();
                    false
                }
                Err(_) => true,
            }
        })
        .count()
}

/// The folder of one run's pending-start reservations.
fn pending_dir(layout: &shprd_git::worktree::Layout, repo_name: &str, run: &str) -> PathBuf {
    shprd_git::integrate::locks_dir(layout).join(format!("{repo_name}-{run}-starting"))
}

/// Takes the run's start lock for `repo`, which is part of its name.
///
/// Keyed on the repository as the integration lock is ([`lock_run_in`]), so two
/// repositories one service serves never wait on one another's start.
pub fn lock_start_in(
    home: &Path,
    repo: &Path,
    repo_name: &str,
    run: &str,
) -> Result<StartLock, CliError> {
    let layout = resolve_layout(Some(home), repo)?;
    let held = take(
        shprd_git::integrate::locks_dir(&layout).join(format!("{repo_name}-{run}-start.lock")),
    )?;
    Ok(StartLock {
        file: held,
        pending: pending_dir(&layout, repo_name, run),
    })
}

/// Opens `path` and takes an exclusive advisory lock on it.
fn take(path: PathBuf) -> Result<std::fs::File, CliError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))
            .map_err(CliError::other)?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))
        .map_err(CliError::other)?;
    shprd_git::integrate::lock_within(&file, shprd_git::integrate::LOCK_WAIT)
        .with_context(|| format!("locking {}", path.display()))
        .map_err(CliError::other)?;
    // The start lock is the CLI's own: no verb outside this binary reads it.
    Ok(file)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    /// A temp home, kept alive by the returned directory.
    fn home() -> (tempfile::TempDir, PathBuf) {
        match tempfile::TempDir::new() {
            Ok(temp) => {
                let path = temp.path().to_path_buf();
                (temp, path)
            }
            Err(err) => panic!("tempdir: {err}"),
        }
    }

    /// The lock is named for the repo and the run, so runs cannot collide.
    #[test]
    fn the_lock_file_is_named_for_the_repo_and_the_run() {
        let layout = shprd_git::worktree::Layout::default_for_home("/home");
        let first = shprd_git::integrate::lock_path_for(&layout, "repo", "r1");
        let other_run = shprd_git::integrate::lock_path_for(&layout, "repo", "r2");
        let other_repo = shprd_git::integrate::lock_path_for(&layout, "other", "r1");
        assert_ne!(first, other_run, "two runs must not share a lock");
        assert_ne!(first, other_repo, "two repos must not share a lock");
    }

    /// The CLI's lock and the service's `try_` lock are one file: a verb that
    /// holds the lock keeps the service's sweep out, and the lock frees on drop.
    #[test]
    fn the_cli_lock_keeps_the_services_try_lock_out() {
        let (_temp, home) = home();
        let repo = home.join("repo");
        let held = match lock_run_in(&home, &repo, "repo", "r1") {
            Ok(lock) => lock,
            Err(err) => panic!("cli lock: {err:#}"),
        };
        // The service builds its layout exactly this way.
        let layout = shprd_git::worktree::Layout::from_settings(&home, &repo);
        match shprd_git::integrate::try_lock_run_in(&layout, "repo", "r1") {
            Ok(None) => {}
            other => panic!(
                "the service took a lock the CLI holds: {:?}",
                other.map(|o| o.is_some())
            ),
        }
        drop(held);
        match shprd_git::integrate::try_lock_run_in(&layout, "repo", "r1") {
            Ok(Some(_)) => {}
            other => panic!("the lock stayed held: {:?}", other.map(|o| o.is_some())),
        }
    }

    /// The start lock is not the integration lock: a start must not hold up a
    /// landing.
    #[test]
    fn the_start_lock_is_not_the_integration_lock() {
        let layout = shprd_git::worktree::Layout::default_for_home("/home");
        let start = shprd_git::integrate::locks_dir(&layout).join("repo-r1-start.lock");
        assert_ne!(
            start,
            shprd_git::integrate::lock_path_for(&layout, "repo", "r1")
        );
    }

    /// A second holder blocks until the first is dropped.
    #[test]
    fn a_second_holder_waits_for_the_first_to_release() {
        let (_temp, home) = home();
        let repo = home.join("repo");
        let held = match lock_run_in(&home, &repo, "repo", "r1") {
            Ok(lock) => lock,
            Err(err) => panic!("first lock: {err:#}"),
        };
        let (tx, rx) = mpsc::channel();
        let waiting = std::thread::spawn({
            let home = home.clone();
            move || {
                let second = lock_run_in(&home, &home.join("repo"), "repo", "r1");
                let _ = tx.send(second.is_ok());
            }
        });
        match rx.recv_timeout(Duration::from_millis(300)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            other => panic!("the second holder did not wait: {other:?}"),
        }
        drop(held);
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(true) => {}
            other => panic!("the second holder never got the lock: {other:?}"),
        }
        if let Err(err) = waiting.join() {
            panic!("the waiting thread panicked: {err:?}");
        }
    }
}
