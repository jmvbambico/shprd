//! Landing a task's verified commits on a run's integration branch.
//!
//! The integration branch is worked on in a worktree of its own, at
//! `<root>/<repo>/<run>/_int`, never in the user's checkout: a cherry-pick that
//! stops on a conflict rewrites the working tree, and shprd is not allowed to
//! do that anywhere a human might be working.

use std::fs::File;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::git::{Git, GitError};
use crate::worktree::{Layout, WorktreeError};

/// The task id that names the integration branch.
const INTEGRATION_BRANCH_TASK: &str = "int";

/// The task id that names the integration worktree's directory. It is not a
/// real task id, so it cannot collide with one.
const INTEGRATION_PATH_TASK: &str = "_int";

/// The integration worktree of one run, and whether this call made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationWorktree {
    /// Where it is on disk: `<root>/<repo>/<run>/_int`.
    pub path: PathBuf,
    /// The branch checked out in it: `<namespace><run>/int` for the run-level
    /// path, or the run's declared integration branch for a local landing.
    pub branch: String,
    /// True when [`open_integration`] created it, false when it was already
    /// there.
    pub created: bool,
}

/// What a finished task claims: its branch, the base it was cut from, the
/// commits it says it made, and the paths it was allowed to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCommits {
    /// The task's branch.
    pub branch: String,
    /// The commit the task's branch was cut from.
    pub base_sha: String,
    /// The commits the task claims, oldest first. Abbreviated ids are accepted
    /// and resolved.
    pub claimed: Vec<String>,
    /// The paths the task declared: a hint for its worker, never a limit.
    pub scope: Vec<String>,
}

/// What landed on the integration branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Integrated {
    /// The integration branch's head after the picks.
    pub new_head: String,
    /// The commits created on the integration branch, oldest first.
    pub picked: Vec<String>,
}

/// Why an integration could not be opened or performed.
#[derive(Debug, Error)]
pub enum IntegrateError {
    /// git failed.
    #[error(transparent)]
    Git(#[from] GitError),
    /// A worktree operation failed.
    #[error(transparent)]
    Worktree(#[from] WorktreeError),
    /// The integration worktree has uncommitted work.
    #[error("integration worktree {path:?} has uncommitted changes")]
    Dirty {
        /// The worktree that is not clean.
        path: PathBuf,
    },
    /// The branch and its worktree exist only one at a time, or the path is on
    /// another branch.
    #[error("integration worktree is in a half state at {path:?} ({branch:?}): {detail}")]
    BadState {
        /// The path that was inspected.
        path: PathBuf,
        /// The branch that should be there.
        branch: String,
        /// What was actually found.
        detail: String,
    },
    /// The commits on the branch are not the commits the task claimed.
    #[error("claimed {} commit(s) but {branch} has {}", claimed.len(), expected.len())]
    ClaimMismatch {
        /// The commits the branch actually has, oldest first.
        expected: Vec<String>,
        /// The commits the task claimed, resolved, in the order given.
        claimed: Vec<String>,
        /// The branch that was inspected.
        branch: String,
    },
    /// The branch has no commits beyond its base.
    #[error("branch {branch:?} has no commits beyond {base:?}")]
    NothingToIntegrate {
        /// The task's branch.
        branch: String,
        /// The base it was cut from.
        base: String,
    },
    /// A cherry-pick failed. The integration worktree is back on the head it
    /// had before the attempt.
    #[error("cherry-pick of {commit} conflicted in {} file(s)", files.len())]
    Conflict {
        /// The commit that failed.
        commit: String,
        /// The files git reported as unmerged.
        files: Vec<String>,
    },
    /// A failed cherry-pick could not be undone.
    #[error("integration worktree is not back at {expected:?} after a failed cherry-pick")]
    NotRestored {
        /// The head that should have been restored.
        expected: String,
    },
}

/// Makes sure the integration worktree excludes shprd's own state.
///
/// An integration worktree an older build made has no `info/exclude` entries, so
/// a landing that reuses it would see `.shprd/` and `.dagr/` as untracked work.
/// The repair is idempotent and costs one file read, so every open makes it.
fn repair_state_excluded(path: &Path) -> Result<(), IntegrateError> {
    crate::worktree::ensure_state_excluded(path)?;
    Ok(())
}

/// Puts a worktree that is not on the integration branch back on it, when that
/// is safe.
///
/// A landing or a sync lets go of the branch by detaching `HEAD`
/// ([`release_integration`]), so a detached `HEAD` at the branch's own tip in a
/// clean worktree is the normal resting state, not a half state. Anything else
/// — another branch, a detached `HEAD` at another commit, or uncommitted work —
/// is refused with what is wrong and what to do about it.
fn reattach_detached(
    at: &Git,
    path: &Path,
    branch: &str,
    checked_out: Option<&str>,
) -> Result<(), IntegrateError> {
    let bad = |detail: String| IntegrateError::BadState {
        path: path.to_path_buf(),
        branch: branch.to_string(),
        detail,
    };
    if let Some(on) = checked_out {
        return Err(bad(format!(
            "it is on the branch {on:?}, not {branch:?}; switch it back or remove the worktree"
        )));
    }
    let head = at.rev_parse("HEAD")?;
    let tip = at.rev_parse(&format!("refs/heads/{branch}"))?;
    // The branch may have moved on since the worktree let go of it (a later
    // landing advanced it); a head that is an ancestor of the tip loses nothing
    // by switching. Any other head holds commits only the detached head has.
    if head != tip
        && at
            .run(&["merge-base", "--is-ancestor", &head, &tip])
            .is_err()
    {
        return Err(bad(format!(
            "it is detached at {head}, which {branch:?} (at {tip}) does not contain; the commits at the detached head would be lost, so move them onto the branch or remove the worktree"
        )));
    }
    if !at.is_clean()? {
        return Err(bad(
            "it is detached and has uncommitted changes; commit or discard them, then try again"
                .to_string(),
        ));
    }
    at.run(&["switch", branch])?;
    Ok(())
}

/// Opens, and on first use creates, the integration worktree of `run`.
///
/// Both the branch `<namespace><run>/int` and the path
/// `<root>/<repo_name>/<run>/_int` are created together, so a second call finds
/// both and reports `created: false`. A half-made integration worktree is dealt
/// with rather than refused: a path whose branch is missing is removed and made
/// again when it holds nothing, and a clean
/// worktree detached at the branch's own tip is re-attached. A worktree holding
/// uncommitted work, commits no branch holds, or another branch, and a path that
/// is not a worktree of this repository, is reported and left untouched, because
/// shprd cannot tell whether a human is behind it. A branch with no worktree is
/// also reported, not repaired.
pub fn open_integration(
    repo: &Path,
    layout: &Layout,
    repo_name: &str,
    run: &str,
    base: &str,
) -> Result<IntegrationWorktree, IntegrateError> {
    let git = Git::new(repo);
    let branch = layout.branch_name(run, INTEGRATION_BRANCH_TASK);
    let path = layout.path(repo_name, run, INTEGRATION_PATH_TASK);
    let branch_exists = git.branch_exists(&branch)?;
    let path_exists = path.exists();
    match (branch_exists, path_exists) {
        (true, true) => {
            let at = Git::new(&path);
            let checked_out = at.current_branch()?;
            if checked_out.as_deref() != Some(branch.as_str()) {
                reattach_detached(&at, &path, &branch, checked_out.as_deref())?;
            }
            repair_state_excluded(&path)?;
            Ok(IntegrationWorktree {
                path,
                branch,
                created: false,
            })
        }
        (false, false) => {
            let base_sha = git.rev_parse(base)?;
            if let Some(parent) = path.parent()
                && let Err(source) = std::fs::create_dir_all(parent)
            {
                return Err(WorktreeError::Io {
                    path: parent.to_path_buf(),
                    source,
                }
                .into());
            }
            let path_text = path_text(&path)?;
            git.run(&["worktree", "add", "-b", &branch, &path_text, &base_sha])?;
            repair_state_excluded(&path)?;
            Ok(IntegrationWorktree {
                path,
                branch,
                created: true,
            })
        }
        (true, false) => Err(IntegrateError::BadState {
            path,
            branch,
            detail: "the branch exists but its worktree does not".to_string(),
        }),
        (false, true) => {
            clear_branchless_worktree(&git, &path, &branch)?;
            create_with_new_branch(&git, &path, &branch, base)
        }
    }
}

/// Creates the branch from `base` together with its worktree at `path`.
fn create_with_new_branch(
    git: &Git,
    path: &Path,
    branch: &str,
    base: &str,
) -> Result<IntegrationWorktree, IntegrateError> {
    let base_sha = git.rev_parse(base)?;
    create_parent(path)?;
    let path_text = path_text(path)?;
    git.run(&["worktree", "add", "-b", branch, &path_text, &base_sha])?;
    repair_state_excluded(path)?;
    Ok(IntegrationWorktree {
        path: path.to_path_buf(),
        branch: branch.to_string(),
        created: true,
    })
}

/// Removes the integration worktree at `path` whose branch is gone, when
/// nothing is lost by it.
///
/// This is the half state a run is left in when its branch is deleted after a
/// merge but the worktree stays. A registered worktree that is detached, clean
/// and whose head is reachable from some other ref holds nothing, so it is
/// removed and the caller makes it again. A worktree with uncommitted work, with
/// commits no ref holds, or on another branch, and a path that is not a worktree
/// of this repository, is refused with what was found and left as it is.
fn clear_branchless_worktree(git: &Git, path: &Path, branch: &str) -> Result<(), IntegrateError> {
    let bad = |detail: String| IntegrateError::BadState {
        path: path.to_path_buf(),
        branch: branch.to_string(),
        detail,
    };
    if !is_worktree_of(git, path)? {
        return Err(bad(
            "the path exists but its branch does not, and it is not a worktree of this repository; remove it by hand"
                .to_string(),
        ));
    }
    let at = Git::new(path);
    if let Some(on) = at.current_branch()? {
        return Err(bad(format!(
            "the branch {branch:?} is gone and the worktree is on {on:?}; switch it or remove the worktree"
        )));
    }
    if !at.is_clean()? {
        return Err(bad(
            "the branch is gone and the worktree has uncommitted changes; commit or discard them, then try again"
                .to_string(),
        ));
    }
    let head = at.rev_parse("HEAD")?;
    if at
        .run(&[
            "for-each-ref",
            "--contains",
            &head,
            "--count=1",
            "--format=%(refname)",
        ])?
        .trim()
        .is_empty()
    {
        return Err(bad(format!(
            "the branch is gone and the worktree is detached at {head}, which no branch holds; move those commits onto a branch or remove the worktree"
        )));
    }
    let path_text = path_text(path)?;
    git.run(&["worktree", "remove", &path_text])?;
    Ok(())
}

/// Whether `path` is a linked worktree registered in `git`'s repository.
fn is_worktree_of(git: &Git, path: &Path) -> Result<bool, IntegrateError> {
    let Ok(want) = path.canonicalize() else {
        return Ok(false);
    };
    let listed = git.run(&["worktree", "list", "--porcelain"])?;
    Ok(listed
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .any(|found| Path::new(found).canonicalize().is_ok_and(|p| p == want)))
}

/// Opens, and on first use creates, a worktree for the run's own integration
/// branch — the branch the run's attempts are cut from.
///
/// Unlike [`open_integration`], the branch is named by the run rather than made
/// up here, and it may already exist: `integration/m9` is a branch a human can
/// have made before the run started. The worktree is at
/// `<root>/<repo_name>/<run>/_int`, never in the user's checkout. An existing
/// branch with no worktree gets one, and a path whose branch is missing is
/// removed and made again when it holds nothing, as [`open_integration`] does.
///
/// # Errors
///
/// Fails when git cannot be driven, when the path is occupied by a worktree on
/// another branch, or when the branch is missing and its path holds uncommitted
/// work, commits no ref holds, or is not a worktree of this repository: that is
/// reported and left untouched.
pub fn open_integration_branch(
    repo: &Path,
    layout: &Layout,
    repo_name: &str,
    run: &str,
    branch: &str,
    base: &str,
) -> Result<IntegrationWorktree, IntegrateError> {
    let git = Git::new(repo);
    let path = layout.path(repo_name, run, INTEGRATION_PATH_TASK);
    let branch_exists = git.branch_exists(branch)?;
    let path_exists = path.exists();
    match (branch_exists, path_exists) {
        (true, true) => {
            let at = Git::new(&path);
            match at.current_branch()? {
                Some(on) if on == branch => {}
                // Between lands the worktree is detached so the person's own
                // checkout may hold the branch; a landing takes it back, and git
                // refuses (with its own reason) when the person holds it now.
                // `reattach_detached` checks the detached head is at the
                // branch's tip and the tree clean before it switches.
                None => reattach_detached(&at, &path, branch, None)?,
                Some(on) => {
                    return Err(IntegrateError::BadState {
                        path,
                        branch: branch.to_string(),
                        detail: format!("it is on {on:?}, not {branch:?}"),
                    });
                }
            }
            repair_state_excluded(&path)?;
            Ok(IntegrationWorktree {
                path,
                branch: branch.to_string(),
                created: false,
            })
        }
        (true, false) => {
            create_parent(&path)?;
            let path_text = path_text(&path)?;
            git.run(&["worktree", "add", &path_text, branch])?;
            repair_state_excluded(&path)?;
            Ok(IntegrationWorktree {
                path,
                branch: branch.to_string(),
                created: true,
            })
        }
        (false, false) => {
            let base_sha = git.rev_parse(base)?;
            create_parent(&path)?;
            let path_text = path_text(&path)?;
            git.run(&["worktree", "add", "-b", branch, &path_text, &base_sha])?;
            repair_state_excluded(&path)?;
            Ok(IntegrationWorktree {
                path,
                branch: branch.to_string(),
                created: true,
            })
        }
        (false, true) => {
            clear_branchless_worktree(&git, &path, branch)?;
            create_with_new_branch(&git, &path, branch, base)
        }
    }
}

/// Opens the integration worktree for a run's recorded integration branch.
///
/// The one entry point every run-level verb (`integrate`, `sync`, `gate`,
/// `approve`, `land`) uses, so they agree with the service's own landing path
/// ([`open_integration_branch`]) on which branch `_int` holds: the run's
/// `integration_branch`, never a second `<namespace><run>/int` branch beside it.
///
/// A run whose integration branch is its base branch (the pre-M8.3 run-level
/// path, which pushes a `<namespace><run>/int` branch of its own and opens its
/// pull request from that) keeps [`open_integration`].
///
/// # Errors
///
/// As [`open_integration`] or [`open_integration_branch`].
pub fn open_run_integration(
    repo: &Path,
    layout: &Layout,
    repo_name: &str,
    run: &str,
    integration_branch: &str,
    base: &str,
) -> Result<IntegrationWorktree, IntegrateError> {
    if integration_branch == base {
        open_integration(repo, layout, repo_name, run, base)
    } else {
        open_integration_branch(repo, layout, repo_name, run, integration_branch, base)
    }
}

/// Lets go of the integration branch: detaches the worktree's `HEAD` at the
/// branch's tip.
///
/// Git lets one worktree hold a branch, so a worktree left on the integration
/// branch keeps the person from `git switch`ing to it in their own checkout. A
/// landing calls this when it is done, and [`open_integration_branch`] takes the
/// branch back for the next one.
///
/// # Errors
///
/// Fails when git cannot detach the worktree.
pub fn release_integration(int: &IntegrationWorktree) -> Result<(), IntegrateError> {
    Git::new(&int.path).run(&["switch", "--detach"])?;
    Ok(())
}

/// One run's exclusive integration lock, released when it is dropped.
///
/// Every verb that writes the integration worktree takes it — `integrate`
/// cherry-picks onto the branch, `sync` merges the base into it, `gate` runs
/// commands in it, `land` reads the head it pushes, `approve` reads the head it
/// stamps — and so does the tick's idle sweep, because detaching `HEAD` under a
/// landing is the same race as merging under one. The lock is an advisory lock
/// on a file under `<home>/.shprd/locks`, so it is held by the process and not by
/// a stale file: the OS drops it however the process ends.
pub struct RunLock {
    /// The open file the lock sits on. Closing it releases the lock.
    _file: File,
}

impl Drop for RunLock {
    /// Unlocks explicitly rather than only closing the file.
    ///
    /// `flock` belongs to the open file description, not the descriptor. A
    /// thread in this process that forks to spawn a child (git, gh) between
    /// this file's open and the child's `exec` hands the child a copy of the
    /// descriptor, and closing ours would then leave the lock held until that
    /// child execs, so a `try_` lock right after a drop could see it still
    /// held. `unlock` releases the description itself, for every holder.
    fn drop(&mut self) {
        let _ = self._file.unlock();
    }
}

impl RunLock {
    /// A lock on a file this caller has already locked itself.
    ///
    /// For a lock whose name the binary owns rather than the library — the
    /// start lock is the CLI's alone — so both still release by dropping the
    /// file, rather than by two implementations of the same advisory lock.
    #[must_use]
    pub fn from_locked(file: File) -> Self {
        Self { _file: file }
    }
}

/// The folder a repository's locks live in, keyed on the repository's real path.
///
/// A lock is keyed on the repository's name and the run, and one service serves
/// several repositories: two of them can share a name and a run id, and their
/// verbs would then wait on one another over two different worktrees. The key
/// is the same one a brief and a review packet carry ([`crate::worktree::Layout::repo_key`]).
#[must_use]
pub fn locks_dir(layout: &crate::worktree::Layout) -> PathBuf {
    let home = layout
        .root
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| layout.root.clone());
    match layout.repo_key() {
        Some(key) => home.join("locks").join(key),
        None => home.join("locks"),
    }
}

/// The file the lock of `run` in `repo_name` sits on, in the repository's own
/// folder of locks: the one path the CLI and the service both take.
#[must_use]
pub fn lock_path_for(layout: &crate::worktree::Layout, repo_name: &str, run: &str) -> PathBuf {
    locks_dir(layout).join(format!("{repo_name}-{run}-int.lock"))
}

/// The file the land lock of `task` in `repo_name` sits on, per repository and
/// task, not per run.
#[must_use]
pub fn land_lock_path_for(
    layout: &crate::worktree::Layout,
    repo_name: &str,
    task: &str,
) -> PathBuf {
    locks_dir(layout).join(format!("{repo_name}-{task}-land.lock"))
}

/// Takes the run's integration lock, waiting up to [`LOCK_WAIT`] for it.
///
/// # Errors
///
/// Fails when the lock file cannot be opened or locked, or when the lock is
/// still held after the wait ([`std::io::ErrorKind::TimedOut`]).
pub fn lock_run_in(
    layout: &crate::worktree::Layout,
    repo_name: &str,
    run: &str,
) -> std::io::Result<RunLock> {
    let file = open_lock(lock_path_for(layout, repo_name, run))?;
    lock_within(&file, LOCK_WAIT)?;
    Ok(RunLock { _file: file })
}

/// Takes the run's integration lock, or answers `None` when something holds it.
///
/// For a caller that must not wait — the tick's idle sweep runs inside a pass,
/// and a landing may hold the lock for as long as a gate takes. `None` means "a
/// verb is working on this worktree right now", which is the one thing the
/// sweep has to stay out of the way of.
///
/// # Errors
///
/// Fails when the lock file cannot be opened, or for any locking error other
/// than the lock being held.
pub fn try_lock_run_in(
    layout: &crate::worktree::Layout,
    repo_name: &str,
    run: &str,
) -> std::io::Result<Option<RunLock>> {
    try_lock_file(lock_path_for(layout, repo_name, run))
}

/// Opens `path` and takes its lock without waiting; `None` when it is held.
fn try_lock_file(path: PathBuf) -> std::io::Result<Option<RunLock>> {
    let file = open_lock(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(RunLock { _file: file })),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => Err(err),
    }
}

/// Takes the task's land lock, waiting up to [`LOCK_WAIT`] for it.
///
/// Whoever holds it is the only one pushing the task's branch, opening or
/// merging its pull request and recording the landing. The lock's folder
/// carries the repository key, so two repositories never wait on one another.
///
/// # Errors
///
/// Fails when the lock file cannot be opened or locked, or when it is still
/// held after the wait ([`std::io::ErrorKind::TimedOut`]).
pub fn lock_land_in(
    layout: &crate::worktree::Layout,
    repo_name: &str,
    task: &str,
) -> std::io::Result<RunLock> {
    let file = open_lock(land_lock_path_for(layout, repo_name, task))?;
    lock_within(&file, LOCK_WAIT)?;
    Ok(RunLock { _file: file })
}

/// [`lock_land_in`] without the wait: `None` when another lander holds it. The
/// service's pass thread uses this so one hung lander cannot freeze the pass.
///
/// # Errors
///
/// Fails when the lock file cannot be opened or for any locking error other
/// than the lock being held.
pub fn try_lock_land_in(
    layout: &crate::worktree::Layout,
    repo_name: &str,
    task: &str,
) -> std::io::Result<Option<RunLock>> {
    try_lock_file(land_lock_path_for(layout, repo_name, task))
}

/// How long a verb waits for a lock another process holds before it gives up.
///
/// A holder that hangs (a git or gh call, now bounded) would otherwise freeze
/// every waiter with no message.
pub const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// Takes an exclusive advisory lock on `file`, polling until `wait` has passed.
///
/// # Errors
///
/// Fails with [`std::io::ErrorKind::TimedOut`] when the lock is still held
/// after `wait`, or with the locking error.
pub fn lock_within(file: &File, wait: std::time::Duration) -> std::io::Result<()> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::Error(err)) => return Err(err),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "timed out waiting for a lock another process holds",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}

/// Opens (making its folder and the file itself) the lock `path` names.
fn open_lock(path: PathBuf) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
}

/// Detaches the integration worktree at `path` when it still sits on a branch.
///
/// For the tick's idle sweep: a base sync (or any other command) re-takes the
/// branch, and nothing else lets it go until the next landing. Does nothing
/// when the path is not a worktree, is already detached, or has uncommitted
/// work (a command may be mid-merge there). Returns true when it detached.
///
/// The caller must hold the run's integration lock ([`try_lock_run_in`]) across
/// this call: a clean worktree on the branch is also what a landing that has not
/// merged yet looks like, and detaching `HEAD` under it would land the merge on
/// a detached head while the branch never moves.
pub fn release_if_held(path: &Path) -> bool {
    if !path.join(".git").exists() {
        return false;
    }
    let git = Git::new(path);
    match (git.current_branch(), git.is_clean()) {
        (Ok(Some(_)), Ok(true)) => git.run(&["switch", "--detach"]).is_ok(),
        _ => false,
    }
}

/// Brings the local `branch` back to the remote's copy of it, when the two differ.
///
/// With a forge, the remote is where a branch lands, so a local ref that is
/// ahead of it or apart from it is a landing that never reached the forge. The
/// remote is fetched first (best effort; offline leaves what is known), and the
/// ref is then moved with `git branch -f`. The commits stay reachable on the task
/// branches and in the reflog. A branch that is checked out in a worktree is left
/// alone, because moving it would change that worktree's files; so is a
/// repository with no forge or a branch the remote does not have. Returns
/// whether the ref moved.
pub fn realign_with_remote(repo: &Path, branch: &str) -> bool {
    matches!(
        realign_outcome(repo, branch, |host| crate::land::gh_authed(repo, host)),
        Realign::Moved
    )
}

/// What [`realign_outcome`] did to the local integration ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Realign {
    /// Nothing to do: no forge, no remote copy, already equal, or the branch is
    /// checked out in a worktree.
    Unchanged,
    /// The local ref moved to the remote's copy.
    Moved,
    /// The local ref holds nothing the remote lacks (equal to it, or only
    /// commits it has by content), so no diverged-ref condition holds.
    Aligned,
    /// The local ref holds commits the remote does not have, even by content.
    /// It is left as it is; these are the local-only commits (`sha subject`).
    Kept(Vec<String>),
}

/// [`realign_with_remote`] with the forge-client check given (see
/// [`crate::land::forge_expected_with`]), reporting what happened.
///
/// A local ref is moved back only when every commit it has that the remote
/// lacks is already on the remote by content (`git cherry` shows only `-`
/// lines: a squash or rebase landing carried them over as new commits). Any
/// other local-only commit is work that exists nowhere else, so the ref is kept
/// and the commits are named in [`Realign::Kept`].
pub fn realign_outcome(repo: &Path, branch: &str, authed: impl Fn(&str) -> bool) -> Realign {
    let git = Git::new(repo);
    // Only a remote with a forge behind it (GitHub, or a host a forge client
    // can drive) is one a landing goes through; any other remote's local
    // branch may hold work that is not on it yet.
    if !crate::land::forge_expected_with(&git, authed) {
        return Realign::Unchanged;
    }
    let Some(remote) = crate::worktree::remote_of(&git) else {
        return Realign::Unchanged;
    };
    let _ = git.run(&["fetch", "--quiet", &remote, branch]);
    let tracking = format!("refs/remotes/{remote}/{branch}");
    let local = format!("refs/heads/{branch}");
    let (Ok(theirs), Ok(ours)) = (git.rev_parse(&tracking), git.rev_parse(&local)) else {
        return Realign::Unchanged;
    };
    if theirs == ours {
        return Realign::Aligned;
    }
    // `git cherry <upstream> <head>`: `+` is a commit of head whose change the
    // upstream lacks, `-` one it already has by content.
    let Ok(cherry) = git.run(&["cherry", &tracking, &local]) else {
        return Realign::Unchanged;
    };
    let only_here: Vec<String> = cherry
        .lines()
        .filter_map(|line| line.strip_prefix("+ "))
        .map(|sha| {
            let sha = sha.trim();
            let subject = git
                .run(&["log", "-1", "--format=%s", sha])
                .unwrap_or_default();
            format!("{} {}", &sha[..sha.len().min(7)], subject.trim())
        })
        .collect();
    if !only_here.is_empty() {
        return Realign::Kept(only_here);
    }
    // `git cherry` skips merge commits (they have no patch id), so a local merge
    // whose conflict resolution exists nowhere else is invisible to it. Any
    // merge commit the remote lacks is such a resolution, and the ref is kept.
    let merges = git
        .run(&["rev-list", "--merges", &format!("{tracking}..{local}")])
        .unwrap_or_default();
    let only_here: Vec<String> = merges
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|sha| {
            let subject = git
                .run(&["log", "-1", "--format=%s", sha])
                .unwrap_or_default();
            format!("{} {}", &sha[..sha.len().min(7)], subject.trim())
        })
        .collect();
    if !only_here.is_empty() {
        return Realign::Kept(only_here);
    }
    // A branch checked out in a worktree must not be moved: that would change
    // that worktree's files under it.
    let held = git
        .run(&["worktree", "list", "--porcelain"])
        .is_ok_and(|list| list.lines().any(|line| line == format!("branch {local}")));
    if held {
        return Realign::Unchanged;
    }
    if git.run(&["branch", "-f", branch, &theirs]).is_ok() {
        Realign::Moved
    } else {
        Realign::Unchanged
    }
}

/// Creates the directory a worktree will sit in.
fn create_parent(path: &Path) -> Result<(), IntegrateError> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if let Err(source) = std::fs::create_dir_all(parent) {
        return Err(WorktreeError::Io {
            path: parent.to_path_buf(),
            source,
        }
        .into());
    }
    Ok(())
}

/// A path as git should see it.
fn path_text(path: &Path) -> Result<String, WorktreeError> {
    match path.to_str() {
        Some(text) => Ok(text.to_string()),
        None => Err(WorktreeError::InvalidId {
            what: "path",
            id: path.display().to_string(),
        }),
    }
}

/// Lands a task's commits on the integration branch.
///
/// Everything is checked before anything is picked: the worktree must be
/// clean and the branch must contain exactly the commits the task claimed.
/// Only then are the commits cherry-picked, oldest first, with `-x` so each one records
/// where it came from.
///
/// A pick that fails leaves the integration worktree on the head it started
/// from and reports [`IntegrateError::Conflict`]; the task's branch is never
/// touched.
pub fn integrate(
    int: &IntegrationWorktree,
    task: &TaskCommits,
) -> Result<Integrated, IntegrateError> {
    let git = Git::new(&int.path);
    if !git.is_clean()? {
        return Err(IntegrateError::Dirty {
            path: int.path.clone(),
        });
    }
    let tip = git.rev_parse_branch(&task.branch)?;
    let expected = commits_between(&git, &task.base_sha, &tip)?;
    if expected.is_empty() {
        return Err(IntegrateError::NothingToIntegrate {
            branch: task.branch.clone(),
            base: task.base_sha.clone(),
        });
    }
    let claimed = resolve_all(&git, &task.claimed)?;
    if claimed != expected {
        return Err(IntegrateError::ClaimMismatch {
            expected,
            claimed,
            branch: task.branch.clone(),
        });
    }
    // The task's declared scope is a hint, not a limit: what the branch changes
    // was judged by its review, so nothing here refuses a path.
    let head = git.head_sha()?;
    let mut picked = Vec::with_capacity(expected.len());
    for commit in &expected {
        if git.run(&["cherry-pick", "-x", commit]).is_err() {
            return Err(undo_failed_pick(&git, &head, commit));
        }
        picked.push(git.head_sha()?);
    }
    Ok(Integrated {
        new_head: git.head_sha()?,
        picked,
    })
}

/// Collects the unmerged files of a failed pick, undoes it, and returns what
/// went wrong.
///
/// The worktree is put back on `head` and the result is verified rather than
/// assumed, so a caller that sees [`IntegrateError::Conflict`] can trust the
/// branch is where it was.
fn undo_failed_pick(git: &Git, head: &str, commit: &str) -> IntegrateError {
    let files = match git.run(&["diff", "--name-only", "-z", "--diff-filter=U"]) {
        Ok(raw) => split_nul(&raw),
        Err(_) => Vec::new(),
    };
    // `--abort` restores what git recorded for itself; the reset that follows
    // is authoritative, and both are needed because an empty pick leaves no
    // sequencer to abort.
    let _ = git.run(&["cherry-pick", "--abort"]);
    let restored = git.run(&["reset", "--hard", head]).is_ok()
        && git.head_sha().ok().as_deref() == Some(head)
        && git.is_clean().unwrap_or(false);
    if !restored {
        return IntegrateError::NotRestored {
            expected: head.to_string(),
        };
    }
    IntegrateError::Conflict {
        commit: commit.to_string(),
        files,
    }
}

/// The commits in `base..tip`, oldest first.
fn commits_between(git: &Git, base: &str, tip: &str) -> Result<Vec<String>, GitError> {
    let range = format!("{base}..{tip}");
    Ok(lines(&git.run(&["rev-list", "--reverse", &range])?))
}

/// Resolves each revision to a full commit id, keeping the order given.
fn resolve_all(git: &Git, revs: &[String]) -> Result<Vec<String>, GitError> {
    revs.iter().map(|rev| git.rev_parse(rev)).collect()
}

/// Non-empty lines of git output.
fn lines(text: &str) -> Vec<String> {
    text.split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Splits NUL-separated git output into fields, dropping the empty tail.
fn split_nul(text: &str) -> Vec<String> {
    text.split('\0')
        .filter(|field| !field.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test unwraps its fixture")]
mod land_lock_tests {
    use super::*;

    #[test]
    fn the_land_lock_is_held_by_one_lander_at_a_time_and_per_task() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let home = temp.path();
        let layout = crate::worktree::Layout::default_for_home(home);
        let first = lock_land_in(&layout, "repo", "T1").expect("the first lock");
        // The same task's lock is taken; another task's is free.
        let held = open_lock(land_lock_path_for(&layout, "repo", "T1")).expect("open");
        assert!(matches!(
            held.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        let other = open_lock(land_lock_path_for(&layout, "repo", "T2")).expect("open");
        assert!(other.try_lock().is_ok());

        // A second lander cannot take the lock while the first holds it, and
        // gets it once the first lets go. Ordering is explicit, never timed:
        // the lander itself proves the lock is held (`try_lock` would block),
        // and only then signals; the parent releases `first` only after that
        // signal, so the lander's check always ran while `first` was held.
        // Its `lock_land` may run before or after the release; either way it
        // returns only once the lock is free.
        let (held_seen, seen) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let lander = scope.spawn(|| {
                let probe = open_lock(land_lock_path_for(&layout, "repo", "T1")).expect("open");
                assert!(matches!(
                    probe.try_lock(),
                    Err(std::fs::TryLockError::WouldBlock)
                ));
                held_seen.send(()).expect("signal");
                lock_land_in(&layout, "repo", "T1").expect("the second lock")
            });
            seen.recv().expect("the lander saw the lock held");
            drop(first);
            // The lander acquires once `first` is gone; join returns only then.
            let second = lander.join().expect("the lander finished");
            assert!(matches!(
                held.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            drop(second);
        });
        // A child another test forks in this process holds a copy of the lock's
        // descriptor (flock belongs to the open file description) until it
        // execs, so the release can lag a few milliseconds: poll, as a real
        // lander does, rather than assert on one instant.
        lock_within(&held, std::time::Duration::from_secs(10)).expect("the lock is free again");
    }

    /// A descriptor copy (what a forked child holds before it execs) must not
    /// keep the lock after the guard drops: the release is immediate.
    #[test]
    fn dropping_the_lock_frees_it_even_while_a_descriptor_copy_lives() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let layout = crate::worktree::Layout::default_for_home(temp.path());
        let held = lock_run_in(&layout, "repo", "r1").expect("the lock");
        let copy = held._file.try_clone().expect("a descriptor copy");
        drop(held);
        let again = try_lock_run_in(&layout, "repo", "r1").expect("try lock");
        assert!(again.is_some(), "a live descriptor copy kept the lock held");
        drop(copy);
    }
}
