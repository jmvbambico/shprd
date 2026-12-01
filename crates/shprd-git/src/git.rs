//! A thin, shell-free runner for the git commands shprd needs.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use shprd_core::spawn;
use thiserror::Error;

/// Why a git invocation did not produce usable output.
#[derive(Debug, Error)]
pub enum GitError {
    /// git could not be started at all.
    #[error("could not run git: {source}")]
    Spawn {
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },
    /// git ran and exited non-zero.
    #[error("git {} failed (exit {code:?}): {stderr}", args.join(" "))]
    Failed {
        /// The arguments, without the leading `git`.
        args: Vec<String>,
        /// The exit code, when the process reported one.
        code: Option<i32>,
        /// Whatever git wrote to stderr, trimmed.
        stderr: String,
    },
}

/// How long a local git call may run before it is killed.
pub const LOCAL_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a git call that talks to a remote may run before it is killed.
pub const NETWORK_TIMEOUT: Duration = Duration::from_secs(120);

/// The deadline for `git <args>`: longer for the verbs that use the network.
fn timeout_for(args: &[&str]) -> Duration {
    let mut iter = args.iter();
    let mut verb = None;
    while let Some(arg) = iter.next() {
        if *arg == "-c" || *arg == "-C" {
            iter.next();
        } else if !arg.starts_with('-') {
            verb = Some(*arg);
            break;
        }
    }
    match verb {
        Some("fetch" | "push" | "pull" | "clone" | "ls-remote") => NETWORK_TIMEOUT,
        _ => LOCAL_TIMEOUT,
    }
}

/// git in one directory.
///
/// Every call runs `git` directly, with prompts disabled and messages forced
/// to the C locale, so output is parseable no matter who runs shprd.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Git {
    /// The directory git runs in.
    dir: PathBuf,
}

impl Git {
    /// A runner for the repository (or worktree) at `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The directory git runs in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Runs `git` with `args` and returns its stdout, less one trailing
    /// newline.
    pub fn run(&self, args: &[&str]) -> Result<String, GitError> {
        let mut command = Command::new("git");
        command
            .args(args)
            .current_dir(&self.dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .stdin(Stdio::null());
        let output = spawn::output_timeout(&mut command, timeout_for(args))
            .map_err(|source| GitError::Spawn { source })?;
        if !output.status.success() {
            return Err(GitError::Failed {
                args: args.iter().map(|arg| (*arg).to_string()).collect(),
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(trim_one_newline(
            String::from_utf8_lossy(&output.stdout).into_owned(),
        ))
    }

    /// The commit HEAD points at.
    pub fn head_sha(&self) -> Result<String, GitError> {
        self.rev_parse("HEAD")
    }

    /// The checked-out branch, or `None` when HEAD is detached.
    pub fn current_branch(&self) -> Result<Option<String>, GitError> {
        let name = self.run(&["rev-parse", "--abbrev-ref", "HEAD"])?;
        if name == "HEAD" || name.is_empty() {
            return Ok(None);
        }
        Ok(Some(name))
    }

    /// True when the working tree has no staged or unstaged changes and no
    /// untracked files.
    pub fn is_clean(&self) -> Result<bool, GitError> {
        Ok(self.run(&["status", "--porcelain"])?.is_empty())
    }

    /// True when a local branch called `branch` exists.
    ///
    /// `branch --list` takes a glob, so an id with `*` or `?` in it would ask a
    /// question about other branches than the one named. `show-ref` takes a
    /// plain ref name instead, and its output is compared rather than trusted:
    /// only the exact `refs/heads/<branch>` line counts.
    pub fn branch_exists(&self, branch: &str) -> Result<bool, GitError> {
        let wanted = format!("refs/heads/{branch}");
        Ok(self
            .run(&["show-ref", "--heads", &wanted])
            .unwrap_or_default()
            .lines()
            .any(|line| {
                line.split_once(' ')
                    .is_some_and(|(_, name)| name.trim() == wanted)
            }))
    }

    /// Resolves `rev` to a commit id.
    ///
    /// A name that is both a branch and a tag would be read as the tag, which
    /// is not the branch a caller named. A caller that asks about a branch asks
    /// about `refs/heads/` by name.
    pub fn rev_parse(&self, rev: &str) -> Result<String, GitError> {
        self.run(&["rev-parse", "--verify", rev])
    }

    /// Resolves the local branch `branch` to a commit id, whatever else shares
    /// its name.
    pub fn rev_parse_branch(&self, branch: &str) -> Result<String, GitError> {
        self.rev_parse(&format!("refs/heads/{branch}"))
    }
}

/// Drops one trailing newline, and the carriage return before it, if any.
fn trim_one_newline(mut text: String) -> String {
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_trailing_newline_goes() {
        assert_eq!(trim_one_newline("a\n".to_string()), "a");
        assert_eq!(trim_one_newline("a\n\n".to_string()), "a\n");
        assert_eq!(trim_one_newline("a".to_string()), "a");
        assert_eq!(trim_one_newline("a\r\n".to_string()), "a");
    }

    #[test]
    fn a_failing_command_reports_its_stderr() {
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("tempdir: {err}"),
        };
        let git = Git::new(dir.path());
        let err = match git.run(&["rev-parse", "HEAD"]) {
            Ok(out) => panic!("a non-repository must fail, got {out:?}"),
            Err(err) => err,
        };
        assert!(matches!(err, GitError::Failed { .. }), "{err:?}");
        assert!(!err.to_string().is_empty());
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    #[test]
    fn network_verbs_get_the_long_deadline() {
        assert_eq!(
            timeout_for(&["fetch", "--quiet", "origin"]),
            NETWORK_TIMEOUT
        );
        assert_eq!(timeout_for(&["-c", "a=b", "push", "x"]), NETWORK_TIMEOUT);
        assert_eq!(timeout_for(&["status"]), LOCAL_TIMEOUT);
    }
}
