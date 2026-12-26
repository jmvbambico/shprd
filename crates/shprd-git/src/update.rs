//! Bringing a task's own branch onto the base it will land on.
//!
//! The base moves while a task waits to be accepted: other tasks land. The
//! engine brings the task's branch up to date by itself, in the task's own
//! worktree, so nobody confirms a sync. A merge, not a rebase, so the commits a
//! review saw keep their ids. A clash is undone and reported with the files and
//! the commits that landed in between, so the worker sent to resolve it gets
//! exactly what it needs.

use std::path::Path;

use thiserror::Error;

use crate::git::{Git, GitError};
use crate::land::{trial_conflicts, undo_failed_merge};

/// What bringing a task's branch onto the base did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskUpdate {
    /// The branch already holds everything the base has.
    UpToDate,
    /// A merge commit joined the base into the branch.
    Merged {
        /// The branch tip before the merge.
        from: String,
        /// The branch tip after it.
        head: String,
        /// The base commit that was merged in.
        base_sha: String,
    },
    /// The merge clashes; nothing was changed.
    Conflict {
        /// The files that would conflict.
        files: Vec<String>,
        /// One line per commit that landed on the base since the branch was cut.
        landed: Vec<String>,
    },
}

/// Why a branch could not be updated.
#[derive(Debug, Error)]
pub enum UpdateError {
    /// git failed.
    #[error(transparent)]
    Git(#[from] GitError),
    /// The worktree has uncommitted work, so it is left alone.
    #[error("the task's worktree has uncommitted changes")]
    Dirty,
    /// A merge that failed could not be undone.
    #[error("the task's worktree is not back at {expected} after a failed merge")]
    NotRestored {
        /// The tip that should have been restored.
        expected: String,
    },
}

/// Merges `base` (a ref or commit) into `branch` in its worktree.
///
/// A clash is found first with a trial merge that touches no worktree, so a
/// conflicting branch is never changed. A worktree that is on another ref, or
/// detached, is put back on `branch` first; one with uncommitted work is
/// refused.
///
/// # Errors
///
/// Fails when git cannot be driven, the worktree is dirty, or a merge that
/// failed could not be undone.
pub fn update_task_branch(
    worktree: &Path,
    branch: &str,
    base: &str,
) -> Result<TaskUpdate, UpdateError> {
    let git = Git::new(worktree);
    let tip = crate::land::tip_of_branch(worktree, branch)?;
    let base_sha = git.rev_parse(&format!("{base}^{{commit}}"))?;
    if git
        .run(&["merge-base", "--is-ancestor", &base_sha, &tip])
        .is_ok()
    {
        return Ok(TaskUpdate::UpToDate);
    }
    if let Some(files) = trial_conflicts(&git, &base_sha, &tip) {
        let landed = landed_between(&git, &base_sha, &tip);
        return Ok(TaskUpdate::Conflict { files, landed });
    }
    if !git.is_clean()? {
        return Err(UpdateError::Dirty);
    }
    if git.current_branch()?.as_deref() != Some(branch) {
        git.run(&["checkout", "--quiet", branch])?;
    }
    let message = format!("Merge {base} into {branch}");
    let args = [
        "merge",
        "--no-ff",
        "--no-edit",
        "-m",
        message.as_str(),
        &base_sha,
    ];
    if let Err(err) = git.run(&args) {
        return Err(match undo_failed_merge(&git, &tip, &base_sha, err) {
            crate::land::LandError::NotRestored { expected } => {
                UpdateError::NotRestored { expected }
            }
            crate::land::LandError::Git(err) => UpdateError::Git(err),
            // The trial said it merges cleanly; a conflict now is the same
            // fact told late, so the worktree is restored and the caller
            // reads it as a clash on the next look.
            _ => UpdateError::Git(GitError::Failed {
                args: vec![String::from("merge")],
                code: None,
                stderr: String::from("the merge clashed after a clean trial"),
            }),
        });
    }
    Ok(TaskUpdate::Merged {
        from: tip,
        head: git.head_sha()?,
        base_sha,
    })
}

/// The commits on `base` that `tip` does not have, one `sha subject` line each,
/// newest first, capped so a long-lived branch does not flood a brief.
pub(crate) fn landed_between(git: &Git, base: &str, tip: &str) -> Vec<String> {
    let range = format!("{tip}..{base}");
    git.run(&["log", "--format=%h %s", "--max-count=20", &range])
        .map(|text| text.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// Whether merging `base` into `tip` changed the task's own lines, judged on
/// the merged `head`: the task's diff against `base` is not the same patch as
/// before the merge.
///
/// # Errors
///
/// Fails when git cannot read a commit.
pub fn own_lines_changed(
    worktree: &Path,
    base: &str,
    before: &str,
    head: &str,
) -> Result<bool, GitError> {
    Ok(!crate::changed::only_base_merged_since(
        worktree, base, before, head,
    )?)
}

/// A running task's branch trial-merged against `base`, with no worktree
/// touched. `Some(None)` when it merges cleanly (or is already up to date),
/// `Some(Some((files, landed)))` with the files that would conflict and the
/// commits on `base` the branch lacks, and `None` when git cannot tell.
pub fn trial_clash(
    repo: &Path,
    worktree: &Path,
    branch: &str,
    base: &str,
) -> Option<Option<(Vec<String>, Vec<String>)>> {
    let git = Git::new(repo);
    let tip = crate::land::task_tip(repo, worktree, branch).ok()?;
    let base_sha = git.rev_parse(&format!("{base}^{{commit}}")).ok()?;
    let outcome = crate::land::trial_merge(&git, &base_sha, &tip)?;
    Some(outcome.map(|files| (files, landed_between(&git, &base_sha, &tip))))
}

/// The commits on `base` that `tip` lacks, one `sha subject` line each.
pub fn landed_since(worktree: &Path, tip: &str, base: &str) -> Vec<String> {
    landed_between(&Git::new(worktree), base, tip)
}

/// The files both the task (since it was cut) and the base (since then) changed.
pub fn overlapping_files(worktree: &Path, tip: &str, base: &str) -> Vec<String> {
    let git = Git::new(worktree);
    let Ok(fork) = git.run(&["merge-base", tip, base]) else {
        return Vec::new();
    };
    let names = |rev: &str| -> std::collections::BTreeSet<String> {
        git.run(&["diff", "--name-only", fork.trim(), rev])
            .map(|text| text.lines().map(str::to_string).collect())
            .unwrap_or_default()
    };
    names(tip).intersection(&names(base)).cloned().collect()
}
