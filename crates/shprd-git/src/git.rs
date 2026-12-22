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

/// The deadline a push gets for `tasks.check_timeout_mins` minutes: a push runs
/// the repository's pre-push hook, which may be as slow as a landing check, so
/// it is bounded by the same setting. Zero minutes is no limit (a century, so a
/// deadline sum cannot overflow).
pub fn push_timeout_for_mins(minutes: u32) -> Duration {
    if minutes == 0 {
        Duration::from_secs(100 * 365 * 24 * 3600)
    } else {
        Duration::from_secs(u64::from(minutes) * 60)
    }
}

/// The deadline for `git <args>`: longer for the verbs that use the network.
///
/// A `push` gets `push_timeout` instead, because it runs the pre-push hook.
fn timeout_for(args: &[&str], push_timeout: Duration) -> Duration {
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
        Some("push") => push_timeout,
        Some("fetch" | "pull" | "clone" | "ls-remote") => NETWORK_TIMEOUT,
        _ => LOCAL_TIMEOUT,
    }
}

/// The lock files a killed git can leave behind in its git directory.
const STALE_LOCKS: [&str; 5] = [
    "index.lock",
    "HEAD.lock",
    "packed-refs.lock",
    "shallow.lock",
    "config.lock",
];

/// The git directory of the checkout at `dir`: `.git` itself, or the folder a
/// linked worktree's `.git` file points at. `None` when `dir` is neither.
fn git_dir_of(dir: &Path) -> Option<PathBuf> {
    let dot_git = dir.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let target = text.trim().strip_prefix("gitdir:")?.trim();
    let path = Path::new(target);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        dir.join(path)
    })
}

/// Removes the lock files a timed-out git left in the git directory of `dir`.
///
/// Only a lock older than the call's deadline goes: a killed git made its lock
/// at least that long ago, and a lock younger than that belongs to someone else
/// who is working right now.
pub fn clear_stale_locks(dir: &Path, older_than: Duration) {
    let Some(git_dir) = git_dir_of(dir) else {
        return;
    };
    for name in STALE_LOCKS {
        let path = git_dir.join(name);
        let old_enough = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= older_than);
        if old_enough {
            let _ = std::fs::remove_file(&path);
        }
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
    /// How long a `git push` may run, hooks included.
    push_timeout: Duration,
}

impl Git {
    /// A runner for the repository (or worktree) at `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            push_timeout: push_timeout_for_mins(shprd_core::settings::DEFAULT_CHECK_TIMEOUT_MINS),
        }
    }

    /// The same runner with `timeout` as the limit on a `git push`.
    #[must_use]
    pub fn with_push_timeout(mut self, timeout: Duration) -> Self {
        self.push_timeout = timeout;
        self
    }

    /// The same runner with the push limit `tasks.check_timeout_mins` sets for
    /// the repository at `repo` under `home`; the default when settings cannot
    /// be read.
    #[must_use]
    pub fn with_settings_push_timeout(self, home: &Path, repo: &Path) -> Self {
        let minutes = shprd_core::settings::Loaded::read(home, Some(repo))
            .map(|loaded| loaded.resolve(None).tasks().check_timeout_mins)
            .unwrap_or(shprd_core::settings::DEFAULT_CHECK_TIMEOUT_MINS);
        self.with_push_timeout(push_timeout_for_mins(minutes))
    }

    /// Pushes `src` (a revision here) to `branch` on `remote`, unless the
    /// remote's `branch` already holds that exact commit: then nothing runs, so
    /// a pre-push hook that fails on empty input is never started for nothing.
    /// `flags` go before the remote. Returns whether a push ran.
    ///
    /// Never passes `--no-verify`: the repository's hook runs.
    pub fn push_branch(
        &self,
        flags: &[&str],
        remote: &str,
        src: &str,
        branch: &str,
    ) -> Result<bool, GitError> {
        let local = self.rev_parse(src)?;
        let there = self
            .run(&[
                "ls-remote",
                "--heads",
                remote,
                &format!("refs/heads/{branch}"),
            ])
            .ok()
            .and_then(|out| out.split_whitespace().next().map(str::to_string));
        if there.as_deref() == Some(local.as_str()) {
            return Ok(false);
        }
        let spec = format!("{src}:refs/heads/{branch}");
        let mut args = vec!["push"];
        args.extend_from_slice(flags);
        args.push(remote);
        args.push(&spec);
        self.run(&args).map(|_| true)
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
        let timeout = timeout_for(args, self.push_timeout);
        let output = spawn::output_timeout(&mut command, timeout).map_err(|source| {
            if source.kind() == std::io::ErrorKind::TimedOut {
                clear_stale_locks(&self.dir, timeout);
            }
            GitError::Spawn { source }
        })?;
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
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn a_timeout_clears_only_old_git_locks() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let git_dir = temp.path().join(".git");
        std::fs::create_dir_all(&git_dir).expect("git dir");
        let old = git_dir.join("index.lock");
        let young = git_dir.join("HEAD.lock");
        for path in [&old, &young] {
            std::fs::write(path, "").expect("lock");
        }
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .expect("open")
            .set_modified(long_ago)
            .expect("mtime");
        clear_stale_locks(temp.path(), Duration::from_secs(60));
        assert!(!old.exists(), "an old lock is stale");
        assert!(
            young.exists(),
            "a young lock belongs to someone working now"
        );
    }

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
        let push = Duration::from_secs(3600);
        assert_eq!(
            timeout_for(&["fetch", "--quiet", "origin"], push),
            NETWORK_TIMEOUT
        );
        assert_eq!(timeout_for(&["-c", "a=b", "push", "x"], push), push);
        assert_eq!(timeout_for(&["status"], push), LOCAL_TIMEOUT);
    }
}
