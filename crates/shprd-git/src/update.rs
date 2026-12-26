//! Bringing a task's own branch onto the base it will land on.
//!
//! The base moves while a task waits to be accepted: other tasks land. The
//! engine brings the task's branch up to date by itself, in the task's own
//! worktree, so nobody confirms a sync. A merge, not a rebase, so the commits a
//! review saw keep their ids. A clash is undone and reported with the files and
//! the commits that landed in between, so the worker sent to resolve it gets
//! exactly what it needs.

use std::path::Path;
use std::time::Duration;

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

/// How a landing clash in generated files is rebuilt: which paths are
/// generated, the command that rebuilds them and how it runs.
#[derive(Debug, Clone, Copy)]
pub struct GeneratedRebuild<'a> {
    /// Globs of the generated paths (`tasks.generated_paths`).
    pub globs: &'a [String],
    /// The command that rebuilds them (`tasks.generated_command`).
    pub command: &'a str,
    /// How long the command may run.
    pub timeout: Duration,
    /// The environment the command runs with, as [`crate::gate::run_gate`] reads it.
    pub env: &'a [(String, Option<String>)],
}

impl GeneratedRebuild<'_> {
    /// Whether `path` is one of the generated paths.
    pub fn covers(&self, path: &str) -> bool {
        self.globs
            .iter()
            .any(|glob| shprd_core::gate::glob_matches(glob, path))
    }

    /// Whether the rebuild is set up (paths and command both named).
    pub fn is_set(&self) -> bool {
        !self.globs.is_empty() && !self.command.trim().is_empty()
    }
}

/// What rebuilding a generated-only clash did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeneratedUpdate {
    /// The clash is not only in generated paths (or nothing is set up):
    /// nothing was touched.
    NotApplicable,
    /// The base was merged with its side of the generated paths, the command
    /// rebuilt them and the result is committed.
    Rebuilt {
        /// The branch tip before the merge.
        from: String,
        /// The branch tip after it.
        head: String,
    },
    /// The rebuild did not work out; the branch is back where it was.
    Failed {
        /// Why, in words a person can read.
        reason: String,
    },
}

/// Brings `base` into `branch` in its worktree when the merge clashes only in
/// generated paths: the base's side of those paths is taken, the rebuild
/// command runs in the worktree, and what it changed in generated paths is
/// committed with the merge.
///
/// `files` is what the clash named (see [`TaskUpdate::Conflict`]). A clash that
/// names nothing, or any file that is not generated, is
/// [`GeneratedUpdate::NotApplicable`] and nothing is touched. A failing
/// command, a command that changed anything other than generated paths, or
/// a merge that clashes elsewhere undoes the merge and says why in
/// [`GeneratedUpdate::Failed`].
///
/// # Errors
///
/// Fails when git cannot be driven, the worktree is dirty, or the undo of a
/// failed merge could not restore the branch.
pub fn rebuild_generated_clash(
    worktree: &Path,
    branch: &str,
    base: &str,
    files: &[String],
    rebuild: &GeneratedRebuild<'_>,
) -> Result<GeneratedUpdate, UpdateError> {
    if !rebuild.is_set() || files.is_empty() || !files.iter().all(|file| rebuild.covers(file)) {
        return Ok(GeneratedUpdate::NotApplicable);
    }
    let git = Git::new(worktree);
    let tip = crate::land::tip_of_branch(worktree, branch)?;
    let base_sha = git.rev_parse(&format!("{base}^{{commit}}"))?;
    if !git.is_clean()? {
        return Err(UpdateError::Dirty);
    }
    if git.current_branch()?.as_deref() != Some(branch) {
        git.run(&["checkout", "--quiet", branch])?;
    }
    let undo = |reason: String| -> Result<GeneratedUpdate, UpdateError> {
        let _ = git.run(&["merge", "--abort"]);
        let restored = git.run(&["reset", "--hard", &tip]).is_ok()
            && git.head_sha().ok().as_deref() == Some(tip.as_str());
        // Whatever the command left untracked is not the branch's.
        let _ = git.run(&["clean", "-fdq"]);
        if !restored {
            return Err(UpdateError::NotRestored {
                expected: tip.clone(),
            });
        }
        Ok(GeneratedUpdate::Failed { reason })
    };
    let message = format!("Merge {base} into {branch}");
    let merge = [
        "merge",
        "--no-ff",
        "--no-edit",
        "-m",
        message.as_str(),
        &base_sha,
    ];
    if git.run(&merge).is_ok() {
        // The trial said it clashes and the merge did not: someone moved
        // something. Not this function's to judge.
        return undo(String::from("the merge did not clash when it was redone"));
    }
    let unmerged = git.run(&["diff", "--name-only", "-z", "--diff-filter=U"])?;
    let unmerged: Vec<String> = unmerged
        .split('\0')
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    if unmerged.is_empty() {
        return undo(String::from("the merge failed without a clash"));
    }
    if let Some(other) = unmerged.iter().find(|file| !rebuild.covers(file)) {
        return undo(format!("the merge also clashes in {other}"));
    }
    for file in &unmerged {
        // The base is "theirs" in a merge of it into the branch. A file the
        // base deleted has no such side and goes away.
        let taken = git.run(&["checkout", "--theirs", "--", file]).is_ok()
            || git.run(&["rm", "--quiet", "-f", "--", file]).is_ok();
        if !taken || git.run(&["add", "-A", "--", file]).is_err() {
            return undo(format!("could not take the base's side of {file}"));
        }
    }
    let run = crate::gate::run_gate(
        worktree,
        &[rebuild.command.trim().to_string()],
        rebuild.timeout,
        rebuild.env,
    );
    if let Some(failed) = run.steps.iter().rfind(|step| step.exit_code != Some(0)) {
        return undo(format!(
            "`{}` failed:\n{}",
            failed.command, failed.output_tail
        ));
    }
    // What the command changed: generated paths are committed with the merge,
    // anything else means it is not the rebuild it was said to be. The base's
    // own cleanly merged changes are already staged, so only what differs from
    // the index (modified, deleted or untracked) is the command's.
    let dirty = git.run(&["ls-files", "-z", "-m", "-d", "-o", "--exclude-standard"])?;
    for path in dirty.split('\0').filter(|path| !path.is_empty()) {
        if !rebuild.covers(path) {
            return undo(format!("the command also changed {path}"));
        }
        if git.run(&["add", "-A", "--", path]).is_err() {
            return undo(format!("could not stage {path}"));
        }
    }
    if git
        .run(&["commit", "--quiet", "--no-edit", "-m", message.as_str()])
        .is_err()
    {
        return undo(String::from("could not commit the rebuilt files"));
    }
    Ok(GeneratedUpdate::Rebuilt {
        from: tip,
        head: git.head_sha()?,
    })
}

#[cfg(test)]
mod generated_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn git_in(dir: &Path, args: &[&str]) -> String {
        Git::new(dir).run(args).expect("git")
    }

    /// A repo whose `feature` branch and `main` both changed `Cargo.lock`, and
    /// `other` when asked to.
    fn clashing(other: bool) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        git_in(repo, &["init", "-q", "-b", "main"]);
        git_in(
            repo,
            &["config", "user.email", "shprd-test@example.invalid"],
        );
        git_in(repo, &["config", "user.name", "shprd test"]);
        std::fs::write(repo.join("Cargo.lock"), "base\n").expect("write");
        std::fs::write(repo.join("other.txt"), "base\n").expect("write");
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "-qm", "seed"]);
        git_in(repo, &["checkout", "-qb", "feature"]);
        std::fs::write(repo.join("Cargo.lock"), "feature\n").expect("write");
        std::fs::write(repo.join("work.txt"), "work\n").expect("write");
        if other {
            std::fs::write(repo.join("other.txt"), "feature\n").expect("write");
        }
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "-qm", "work"]);
        git_in(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("Cargo.lock"), "main\n").expect("write");
        if other {
            std::fs::write(repo.join("other.txt"), "main\n").expect("write");
        }
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "-qm", "main moves"]);
        git_in(repo, &["checkout", "-q", "feature"]);
        dir
    }

    fn rebuild<'a>(globs: &'a [String], command: &'a str) -> GeneratedRebuild<'a> {
        GeneratedRebuild {
            globs,
            command,
            timeout: Duration::from_secs(30),
            env: &[],
        }
    }

    fn clash_files(repo: &Path) -> Vec<String> {
        match update_task_branch(repo, "feature", "main").expect("update") {
            TaskUpdate::Conflict { files, .. } => files,
            other => panic!("expected a clash, got {other:?}"),
        }
    }

    #[test]
    fn a_clash_only_in_generated_paths_takes_the_base_runs_the_command_and_commits() {
        let dir = clashing(false);
        let repo = dir.path();
        let files = clash_files(repo);
        assert_eq!(files, vec!["Cargo.lock".to_string()]);
        let globs = vec!["Cargo.lock".to_string()];
        let out = rebuild_generated_clash(
            repo,
            "feature",
            "main",
            &files,
            &rebuild(&globs, "echo rebuilt from $(cat Cargo.lock) > Cargo.lock"),
        )
        .expect("rebuild");
        let GeneratedUpdate::Rebuilt { from, head } = out else {
            panic!("expected a rebuild, got {out:?}");
        };
        assert_ne!(from, head);
        assert_eq!(
            std::fs::read_to_string(repo.join("Cargo.lock")).expect("lock"),
            "rebuilt from main\n"
        );
        assert!(repo.join("work.txt").exists());
        // The command saw the base's side, and it is a merge of main.
        assert_eq!(
            git_in(repo, &["show", "HEAD:Cargo.lock"]),
            "rebuilt from main"
        );
        assert_eq!(
            git_in(repo, &["rev-list", "--parents", "-n1", "HEAD"])
                .split_whitespace()
                .count(),
            3,
            "a merge commit"
        );
    }

    #[test]
    fn a_base_that_also_moved_an_unrelated_file_still_rebuilds() {
        let dir = clashing(false);
        let repo = dir.path();
        git_in(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("other.txt"), "main moved\n").expect("write");
        git_in(repo, &["commit", "-qam", "main moves another file"]);
        git_in(repo, &["checkout", "-q", "feature"]);
        let files = clash_files(repo);
        assert_eq!(files, vec!["Cargo.lock".to_string()]);
        let globs = vec!["Cargo.lock".to_string()];
        let out = rebuild_generated_clash(
            repo,
            "feature",
            "main",
            &files,
            &rebuild(&globs, "echo rebuilt > Cargo.lock"),
        )
        .expect("rebuild");
        assert!(matches!(out, GeneratedUpdate::Rebuilt { .. }), "{out:?}");
        assert_eq!(
            std::fs::read_to_string(repo.join("other.txt")).expect("other"),
            "main moved\n"
        );
        assert!(git_in(repo, &["status", "--porcelain"]).is_empty());
    }

    #[test]
    fn a_clash_that_also_touches_other_files_is_left_alone() {
        let dir = clashing(true);
        let repo = dir.path();
        let files = clash_files(repo);
        let globs = vec!["Cargo.lock".to_string()];
        let tip = git_in(repo, &["rev-parse", "HEAD"]);
        let out =
            rebuild_generated_clash(repo, "feature", "main", &files, &rebuild(&globs, "true"))
                .expect("rebuild");
        assert_eq!(out, GeneratedUpdate::NotApplicable);
        assert_eq!(git_in(repo, &["rev-parse", "HEAD"]), tip);
    }

    #[test]
    fn nothing_set_means_nothing_is_rebuilt() {
        let dir = clashing(false);
        let repo = dir.path();
        let files = clash_files(repo);
        let none: Vec<String> = Vec::new();
        let out = rebuild_generated_clash(repo, "feature", "main", &files, &rebuild(&none, "true"))
            .expect("rebuild");
        assert_eq!(out, GeneratedUpdate::NotApplicable);
    }

    #[test]
    fn a_failing_command_or_one_that_touches_other_files_puts_the_branch_back() {
        for command in [
            "echo NOPE; exit 3",
            "echo x > stray.txt; echo y > Cargo.lock",
        ] {
            let dir = clashing(false);
            let repo = dir.path();
            let files = clash_files(repo);
            let globs = vec!["Cargo.lock".to_string()];
            let tip = git_in(repo, &["rev-parse", "HEAD"]);
            let out =
                rebuild_generated_clash(repo, "feature", "main", &files, &rebuild(&globs, command))
                    .expect("rebuild");
            let GeneratedUpdate::Failed { reason } = out else {
                panic!("expected a failure for {command:?}, got {out:?}");
            };
            assert!(!reason.is_empty());
            assert_eq!(git_in(repo, &["rev-parse", "HEAD"]), tip);
            assert!(git_in(repo, &["status", "--porcelain"]).is_empty());
        }
    }
}
