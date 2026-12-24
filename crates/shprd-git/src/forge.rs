//! The forge seam: everything shprd knows about pull requests.
//!
//! Work lands through pull requests, and shprd drives them through a forge —
//! `gh` in production, [`FakeForge`] in tests. Since M8.3 every task has its
//! own pull request, so the caller passes the task's branch to [`Forge::find_open`]
//! and the commit it means to merge to [`Forge::merge`]; the run-wide path is
//! kept for the old integration branch and uses the same calls. The trait is the
//! whole contract: find an open pull request, create one, refresh its body, read
//! its status, merge one commit. Nothing here pushes, and nothing here decides
//! policy: the caller asks the questions, and [`PrStatus`] holds the answers.
//!
//! Every command runs as a program, never through a shell, so a branch name or
//! a title can never turn into a command.

#[cfg(any(test, debug_assertions))]
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use shprd_core::spawn;
use thiserror::Error;

/// A pull request, as the forge numbers and links it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pr {
    /// The forge's number for it.
    pub number: u64,
    /// The URL a human opens to read, approve or merge it.
    pub url: String,
    /// The branch it proposes to merge.
    pub head: String,
}

/// Where a branch's newest pull request stands, open, merged or closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrLook {
    /// The URL a human opens to read it.
    pub url: String,
    /// True while the forge still has it open.
    pub open: bool,
}

/// What the forge says about a pull request right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrStatus {
    /// True when a human approved the pull request.
    pub approved: bool,
    /// Whether its checks passed: `None` while they are still running.
    pub checks_passed: Option<bool>,
    /// True when the forge has merged it.
    pub merged: bool,
    /// The commit the pull request's head branch points at.
    pub head_sha: String,
    /// Why `checks_passed` is `None`, when it is.
    pub checks_detail: ChecksDetail,
}

/// Why a pull request has no checks verdict.
///
/// `checks_passed: None` hides three different situations: no check exists at
/// all (a repository with no CI, or a workflow that does not match the pull
/// request), checks that are still running, and checks that only ever had
/// cancelled runs. The first two wait on nothing the engine can see, so the
/// land step times them out and asks a person.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChecksDetail {
    /// The forge reported no checks at all for the pull request.
    pub none_reported: bool,
    /// The checks that have not finished: running, queued, or cancelled with
    /// no other run to decide them. Sorted and de-duplicated.
    pub unfinished: Vec<String>,
    /// The checks whose only runs were cancelled, with none running or
    /// finished beside them: a job that never got a runner. A subset of
    /// `unfinished`; the engine reruns these itself.
    pub cancelled: Vec<String>,
    /// The forge says the pull request conflicts with its base (`CONFLICTING`,
    /// or a `DIRTY` merge state). A forge runs no pull request workflow for such
    /// a pull request, so it has no checks: the cause is the clash, not the CI.
    /// `UNKNOWN` (not computed yet) is `false`: the wait goes on.
    pub conflicting: bool,
}

/// What asking the forge to record an approving review came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    /// The forge recorded the approving review.
    Approved,
    /// The forge refused because the signed-in account opened the pull request:
    /// nobody can approve their own pull request, so no review was recorded.
    OwnPullRequest,
}

/// The head commits of merged pull requests, by head branch name. A branch can
/// have had several pull requests, so each name holds every merged head.
pub type MergedHeads = BTreeMap<String, BTreeSet<String>>;

/// How long one `gh` call may run before it is killed.
pub const FORGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Why a forge operation failed.
#[derive(Debug, Error)]
pub enum ForgeError {
    /// The forge's program could not be started at all.
    #[error("could not run the forge: {source}")]
    Spawn {
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },
    /// The forge's program ran and exited non-zero.
    #[error("forge {} failed (exit {code:?}): {stderr}", args.join(" "))]
    Failed {
        /// The arguments, without the leading program name.
        args: Vec<String>,
        /// The exit code, when the process reported one.
        code: Option<i32>,
        /// Whatever it wrote to stderr, trimmed.
        stderr: String,
    },
    /// A script or an answer could not be read.
    #[error("cannot read {path}: {source}")]
    Io {
        /// The file that failed.
        path: PathBuf,
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },
    /// The forge's output was well-formed enough to start but not to use.
    #[error("cannot read the forge's answer ({what}): {detail}")]
    Parse {
        /// What was being parsed.
        what: String,
        /// What was wrong with it.
        detail: String,
    },
}

/// The forge operations a landing needs.
pub trait Forge {
    /// The open pull request whose head is `head`, if there is one.
    ///
    /// # Errors
    ///
    /// Fails when the forge cannot be asked.
    fn find_open(&self, head: &str) -> Result<Option<Pr>, ForgeError>;

    /// The newest pull request whose head is `head`, open, merged or closed, or
    /// `None` when there never was one (or the forge cannot say).
    ///
    /// # Errors
    ///
    /// Fails when the forge cannot be asked.
    fn newest(&self, _head: &str) -> Result<Option<PrLook>, ForgeError> {
        Ok(None)
    }

    /// The newest merged pull request whose head is `head`, or `None` when
    /// none merged (or the forge cannot say).
    ///
    /// # Errors
    ///
    /// Fails when the forge cannot be asked.
    fn find_merged(&self, _head: &str) -> Result<Option<Pr>, ForgeError> {
        Ok(None)
    }

    /// The base branch of the open pull request whose head is `head`, or `None`
    /// when it has no open pull request (or the forge cannot say).
    ///
    /// # Errors
    ///
    /// Fails when the forge cannot be asked.
    fn open_base(&self, _head: &str) -> Result<Option<String>, ForgeError> {
        Ok(None)
    }

    /// Every merged pull request's head branch and the commit that head was at
    /// when it merged (`headRefOid`), in one listing rather than one call per
    /// branch. A forge that cannot list them answers with nothing.
    ///
    /// # Errors
    ///
    /// Fails when the forge cannot be asked.
    fn merged_heads(&self) -> Result<MergedHeads, ForgeError> {
        Ok(MergedHeads::new())
    }

    /// Tells the forge the branch `head` was just pushed, so anything it
    /// remembers about that branch's pull request is stale. A forge that
    /// remembers nothing ignores it.
    fn invalidate(&self, _head: &str) {}

    /// When the forge's rate limit resets, in seconds since the Unix epoch, for
    /// a forge that can say. `None` when it does not know.
    fn rate_limit_reset(&self) -> Option<u64> {
        None
    }

    /// A line the forge wants the coordinator to hear, handed out once (a
    /// spent rate limit, say). `None` when there is nothing new to say.
    fn take_notice(&self) -> Option<String> {
        None
    }

    /// Opens a pull request from `head` into `base`, with `title` and the body
    /// read from `body_file`.
    ///
    /// # Errors
    ///
    /// Fails when the forge refuses to create it.
    fn create(
        &self,
        base: &str,
        head: &str,
        title: &str,
        body_file: &Path,
    ) -> Result<Pr, ForgeError>;

    /// Replaces the body of pull request `number` with `body_file`'s contents.
    ///
    /// # Errors
    ///
    /// Fails when the forge refuses to edit it.
    fn edit_body(&self, number: u64, body_file: &Path) -> Result<(), ForgeError>;

    /// What the forge says about pull request `number`.
    ///
    /// # Errors
    ///
    /// Fails when the forge cannot be asked.
    fn status(&self, number: u64) -> Result<PrStatus, ForgeError>;

    /// Squash-merges pull request `number`, and only while its head is
    /// `head_sha`.
    ///
    /// Naming the commit is what keeps a landing honest: a branch that moved
    /// between the read and the merge is refused by the forge rather than
    /// merged at a commit nobody looked at.
    ///
    /// # Errors
    ///
    /// Fails when the forge refuses to merge it.
    fn merge(&self, number: u64, head_sha: &str) -> Result<(), ForgeError>;

    /// Squash-merges pull request `number` at `head_sha` overriding the base
    /// branch's protection, as the signed-in account (an admin merge). Only the
    /// person's own approve and merge uses it, after a plain merge is refused.
    ///
    /// # Errors
    ///
    /// Fails when the forge refuses, or cannot merge as admin.
    fn merge_admin(&self, number: u64, head_sha: &str) -> Result<(), ForgeError> {
        let _ = head_sha;
        Err(ForgeError::Failed {
            args: vec!["pr".to_string(), "merge".to_string(), number.to_string()],
            code: None,
            stderr: String::from("this forge cannot merge as admin"),
        })
    }

    /// Posts an approving review on pull request `number` as the signed-in
    /// account. A pull request that account opened cannot be approved by it:
    /// that is [`Approval::OwnPullRequest`], not an error, so a caller can go on
    /// to merge without a review.
    ///
    /// # Errors
    ///
    /// Fails when the forge refuses for any other reason, or cannot approve.
    fn approve(&self, number: u64) -> Result<Approval, ForgeError> {
        Err(ForgeError::Failed {
            args: vec!["pr".to_string(), "review".to_string(), number.to_string()],
            code: None,
            stderr: String::from("this forge cannot approve a pull request"),
        })
    }

    /// Whether pull request `number` merges cleanly into its base right now:
    /// `Some(false)` when the forge says it conflicts, `None` when it cannot
    /// say yet (a forge computes this lazily) or does not report it.
    ///
    /// # Errors
    ///
    /// Fails when the forge cannot be asked.
    fn mergeable(&self, number: u64) -> Result<Option<bool>, ForgeError> {
        let _ = number;
        Ok(None)
    }

    /// The names of pull request `number`'s checks that failed, in the order
    /// the forge lists them. Empty when none failed or the forge does not say.
    ///
    /// # Errors
    ///
    /// Fails when the forge cannot be asked.
    fn failing_checks(&self, number: u64) -> Result<Vec<String>, ForgeError> {
        let _ = number;
        Ok(Vec::new())
    }

    /// The last lines of the log of pull request `number`'s failed check
    /// `check`. Empty when the forge does not say.
    ///
    /// # Errors
    ///
    /// Fails when the forge cannot be asked.
    fn failure_log(&self, number: u64, check: &str) -> Result<String, ForgeError> {
        let _ = (number, check);
        Ok(String::new())
    }

    /// The link to the run of pull request `number`'s failed check `check`.
    /// `None` when the forge does not say.
    ///
    /// # Errors
    ///
    /// Fails when the forge cannot be asked.
    fn failure_link(&self, number: u64, check: &str) -> Result<Option<String>, ForgeError> {
        let _ = (number, check);
        Ok(None)
    }

    /// Reruns the runs of pull request `number` whose checks were only ever
    /// cancelled (a job no runner picked up), and returns the names of the
    /// checks it asked the forge to rerun. A forge that cannot rerun does
    /// nothing and returns none.
    ///
    /// # Errors
    ///
    /// Fails when the forge cannot be asked or refuses the rerun.
    fn rerun_cancelled(&self, number: u64) -> Result<Vec<String>, ForgeError> {
        let _ = number;
        Ok(Vec::new())
    }

    /// Closes pull request `number` unmerged, leaving `comment` on it.
    ///
    /// A forge that cannot close one does nothing: the stale pull request is
    /// then left for a human, and a fresh attempt opens its own.
    ///
    /// # Errors
    ///
    /// Fails when the forge refuses to close it.
    fn close(&self, number: u64, comment: &str) -> Result<(), ForgeError> {
        let _ = (number, comment);
        Ok(())
    }
}

/// The real forge: `gh`, run in the repository the pull request belongs to.
///
/// The directory decides which repository `gh` talks about, so it is always an
/// explicit path and never the caller's working directory.
#[derive(Debug, Clone)]
pub struct GhForge {
    /// The directory `gh` runs in.
    dir: PathBuf,
    /// The program to run: `gh`, or a test double naming itself `gh`.
    program: String,
    /// The `gh` account every call is pinned to, when one is.
    user: Option<String>,
    /// The pinned account's token, fetched once on first use.
    token: std::sync::Arc<std::sync::OnceLock<Token>>,
}

/// A token from `gh auth token`: it is only ever handed to a child's
/// environment, so it has no way to be printed or logged.
struct Token(String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(..)")
    }
}

/// What `gh pr view` answers: approved, merged, head, and the checks verdict
/// when the reply carried the rollup.
type PrView = (
    bool,
    bool,
    String,
    bool,
    Option<(Option<bool>, ChecksDetail)>,
);

impl GhForge {
    /// A forge that runs `gh` in `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            program: String::from("gh"),
            user: None,
            token: std::sync::Arc::default(),
        }
    }

    /// The same forge, pinned to `user`: every call passes `GH_TOKEN` from
    /// `gh auth token -u <user>` instead of using whichever account is active.
    /// An empty name pins nothing.
    #[must_use]
    pub fn with_user(mut self, user: &str) -> Self {
        let user = user.trim();
        self.user = (!user.is_empty()).then(|| user.to_string());
        self
    }

    /// How many trailing log lines a failed check's finding carries.
    const LOG_TAIL_LINES: usize = 40;

    /// The run id in a check's link (`.../actions/runs/<id>/job/<id>`), if any.
    fn run_id_from_link(link: &str) -> Option<String> {
        let rest = link.split("/runs/").nth(1)?;
        let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
        (!id.is_empty()).then_some(id)
    }

    /// The last `n` lines of `text`.
    fn tail_lines(text: &str, n: usize) -> String {
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(n)..].join("\n")
    }

    /// The same forge, running `program` instead of `gh`.
    ///
    /// Only tests use this: it lets a script stand in for `gh` so the argument
    /// vectors and the parsing are exercised without a network or a login.
    #[cfg(test)]
    fn with_program(dir: impl Into<PathBuf>, program: &str) -> Self {
        Self {
            dir: dir.into(),
            program: program.to_string(),
            user: None,
            token: std::sync::Arc::default(),
        }
    }

    /// Runs the program and returns its raw output, whatever its exit status.
    fn exec(&self, args: &[String]) -> Result<Output, ForgeError> {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .current_dir(&self.dir)
            .env("GH_PROMPT_DISABLED", "1")
            .env("LC_ALL", "C")
            .stdin(Stdio::null());
        if let Some(token) = self.pinned_token()? {
            command.env("GH_TOKEN", token);
        }
        spawn::output_timeout(&mut command, FORGE_TIMEOUT)
            .map_err(|source| ForgeError::Spawn { source })
    }

    /// The pinned account's token, read once with `gh auth token -u <user>`;
    /// `None` when no account is pinned. The token is never printed or logged,
    /// and a failure names the account, not the token.
    fn pinned_token(&self) -> Result<Option<&str>, ForgeError> {
        let Some(user) = &self.user else {
            return Ok(None);
        };
        if let Some(token) = self.token.get() {
            return Ok(Some(&token.0));
        }
        let args = vec![
            "auth".to_string(),
            "token".to_string(),
            "-u".to_string(),
            user.clone(),
        ];
        let mut command = Command::new(&self.program);
        command
            .args(&args)
            .current_dir(&self.dir)
            .env("GH_PROMPT_DISABLED", "1")
            .env("LC_ALL", "C")
            .env_remove("GH_TOKEN")
            .stdin(Stdio::null());
        let output = spawn::output_timeout(&mut command, FORGE_TIMEOUT)
            .map_err(|source| ForgeError::Spawn { source })?;
        let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !output.status.success() || token.is_empty() {
            return Err(ForgeError::Failed {
                args,
                code: output.status.code(),
                stderr: format!(
                    "no token for the gh account {user} (is it logged in?): {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            });
        }
        Ok(Some(&self.token.get_or_init(|| Token(token)).0))
    }

    /// Runs the program and returns its trimmed stdout, or why it failed.
    fn run(&self, args: &[String]) -> Result<String, ForgeError> {
        let output = self.exec(args)?;
        if !output.status.success() {
            return Err(ForgeError::Failed {
                args: args.to_vec(),
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// `gh pr view <n> --json reviewDecision,state,headRefOid`, parsed.
    fn view(&self, number: u64) -> Result<PrView, ForgeError> {
        let args = vec![
            "pr".to_string(),
            "view".to_string(),
            number.to_string(),
            "--json".to_string(),
            "reviewDecision,state,headRefOid,statusCheckRollup,mergeable,mergeStateStatus"
                .to_string(),
        ];
        let text = self.run(&args)?;
        let value: Value = self.parse(&text, "pr view")?;
        let approved = matches!(value.get("reviewDecision"), Some(Value::String(decision)) if decision == "APPROVED");
        let merged = matches!(value.get("state"), Some(Value::String(state)) if state == "MERGED");
        let head_sha = self.text(&value, "headRefOid")?;
        // The same call says whether the pull request conflicts with its base.
        let conflicting = value.get("mergeable").and_then(Value::as_str) == Some("CONFLICTING")
            || value.get("mergeStateStatus").and_then(Value::as_str) == Some("DIRTY");
        // One call answers the checks too; a reply without the rollup (an old
        // `gh`) leaves them to `gh pr checks`.
        let verdict = value
            .get("statusCheckRollup")
            .and_then(Value::as_array)
            .map(|rows| {
                let (verdict, _, unfinished) = Self::rollup_full(rows);
                let detail = ChecksDetail {
                    none_reported: rows.is_empty(),
                    unfinished,
                    cancelled: Self::rollup_cancelled(rows),
                    conflicting,
                };
                (verdict, detail)
            });
        Ok((approved, merged, head_sha, conflicting, verdict))
    }

    /// The verdict of a rollup together with the names of its failed checks,
    /// sorted and de-duplicated: the verdict and the names come from the same
    /// rows, so a red verdict always has the names it is red for.
    fn rollup_summary(rows: &[Value]) -> (Option<bool>, Vec<String>) {
        let (verdict, names, _) = Self::rollup_full(rows);
        (verdict, names)
    }

    /// [`Self::rollup_summary`] plus the names of the checks that have not
    /// finished (running, queued, or cancelled with no other run), which is
    /// what a card names when a check never settles.
    ///
    /// A verdict is `None` while any check is unfinished or when there are no
    /// rows; the third element says which checks hold it.
    fn rollup_full(rows: &[Value]) -> (Option<bool>, Vec<String>, Vec<String>) {
        let mut unfinished: Vec<String> = Vec::new();
        let mut failed = false;
        let mut pending = false;
        let mut names: Vec<String> = Vec::new();
        // Per check: whether a run is unfinished, and the newest real result.
        type Newest = Option<(String, bool)>;
        let mut runs: Vec<(String, bool, Newest)> = Vec::new();
        for row in rows {
            let text = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or("");
            // A check run has a status and a conclusion; a commit status a state.
            let state = text("state");
            if !state.is_empty() {
                match state {
                    "FAILURE" | "ERROR" => {
                        failed = true;
                        let name = [text("context"), text("name")]
                            .into_iter()
                            .find(|name| !name.is_empty());
                        names.extend(name.map(str::to_string));
                    }
                    "PENDING" | "EXPECTED" => {
                        pending = true;
                        let name = [text("context"), text("name")]
                            .into_iter()
                            .find(|name| !name.is_empty());
                        unfinished.extend(name.map(str::to_string));
                    }
                    _ => {}
                }
                continue;
            }
            let key = format!("{}\u{0}{}", text("workflowName"), text("name"));
            let at = match runs.iter().position(|run| run.0 == key) {
                Some(at) => at,
                None => {
                    runs.push((key, false, None));
                    runs.len() - 1
                }
            };
            if text("status") != "COMPLETED" {
                runs[at].1 = true;
                continue;
            }
            let conclusion = text("conclusion");
            // A stale run is not a result either: `gh` reads it as pending.
            if conclusion == "CANCELLED" || conclusion == "STALE" {
                continue;
            }
            let bad = matches!(
                conclusion,
                "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "ACTION_REQUIRED"
            );
            let when = text("completedAt").to_string();
            if runs[at]
                .2
                .as_ref()
                .is_none_or(|(newest, _)| when >= *newest)
            {
                runs[at].2 = Some((when, bad));
            }
        }
        for (key, running, result) in &runs {
            let name = key.split('\u{0}').nth(1).unwrap_or(key);
            match result {
                _ if *running => {
                    pending = true;
                    unfinished.push(name.to_string());
                }
                None => {
                    pending = true;
                    unfinished.push(name.to_string());
                }
                Some((_, true)) => {
                    failed = true;
                    if let Some(name) = key.split('\u{0}').nth(1) {
                        names.push(name.to_string());
                    }
                }
                Some((_, false)) => {}
            }
        }
        names.sort();
        names.dedup();
        unfinished.sort();
        unfinished.dedup();
        let verdict = if rows.is_empty() || pending {
            None
        } else {
            Some(!failed)
        };
        (verdict, names, unfinished)
    }

    /// The names of the checks in a rollup whose every run was cancelled (or
    /// stale), with no run in flight and none finished: a job no runner picked
    /// up. Sorted and de-duplicated.
    fn rollup_cancelled(rows: &[Value]) -> Vec<String> {
        // Per check: (saw a cancelled run, saw any other run).
        let mut seen: BTreeMap<String, (bool, bool)> = BTreeMap::new();
        for row in rows {
            let text = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or("");
            if !text("state").is_empty() {
                continue;
            }
            let entry = seen.entry(text("name").to_string()).or_default();
            let cancelled = text("status") == "COMPLETED" && text("conclusion") == "CANCELLED";
            if cancelled {
                entry.0 = true;
            } else {
                entry.1 = true;
            }
        }
        seen.into_iter()
            .filter(|(name, (cancelled, other))| *cancelled && !*other && !name.is_empty())
            .map(|(name, _)| name)
            .collect()
    }

    /// `gh pr checks <n>`, read as a verdict plus the names of failed checks.
    ///
    /// `gh` exits nonzero when checks are pending (8) or failing (1), but
    /// still prints one tab-separated row per check on stdout, so the rows are
    /// kept and read whatever the exit code. A failed row is a failure even
    /// when others are still pending.
    fn checks(&self, number: u64) -> Result<(Option<bool>, Vec<String>, ChecksDetail), ForgeError> {
        let args = vec!["pr".to_string(), "checks".to_string(), number.to_string()];
        let output = self.exec(&args)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_rate_limited(&stderr) {
            // A spent rate limit exits 1 like a failing check, with no rows:
            // read as a verdict it would fail every check on the board.
            return Err(ForgeError::Failed {
                args,
                code: output.status.code(),
                stderr: stderr.trim().to_string(),
            });
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let failed = Self::failed_rows(&stdout);
        // A cancelled row is not a result: it leaves its check pending unless
        // another run of the same check passed.
        let pending = Self::has_pending_rows(&stdout) || Self::has_unanswered_cancel(&stdout);
        let none_reported = output.status.code() == Some(1)
            && stderr.to_ascii_lowercase().contains("no checks reported");
        let mut unfinished: Vec<String> =
            Self::rows_in_state(&stdout, &["pending", "queued", "in_progress", "waiting"])
                .map(str::to_string)
                .collect();
        unfinished.extend(
            Self::rows_in_state(&stdout, &["cancel", "cancelled"])
                .filter(|name| {
                    !Self::rows_in_state(
                        &stdout,
                        &["pass", "success", "fail", "failure", "error", "timed_out"],
                    )
                    .any(|other| other == *name)
                })
                .map(str::to_string),
        );
        unfinished.sort();
        unfinished.dedup();
        // Cancelled with nothing else of that name running or finished: a rerun
        // already in flight (a pending or queued row) is not a runner shortage.
        let mut cancelled: Vec<String> = Self::rows_in_state(&stdout, &["cancel", "cancelled"])
            .filter(|name| unfinished.iter().any(|other| other == name))
            .filter(|name| {
                !Self::rows_in_state(&stdout, &["pending", "queued", "in_progress", "waiting"])
                    .any(|other| other == *name)
            })
            .map(str::to_string)
            .collect();
        cancelled.sort();
        cancelled.dedup();
        let detail = ChecksDetail {
            none_reported,
            unfinished,
            cancelled,
            conflicting: false,
        };
        let verdict = match output.status.code() {
            Some(0) => Some(true),
            // A failed row is red only once the run has finished: reading it
            // while other checks still run fetches a log that is not there yet.
            Some(1 | 8) if !failed.is_empty() && !pending => Some(false),
            Some(1 | 8) if !failed.is_empty() => None,
            // Only cancelled duplicates left (exit 1): another run decides.
            Some(1) if Self::has_unanswered_cancel(&stdout) => None,
            // Cancelled duplicates beside passes: passed, unless a check is
            // still pending, which stays no verdict.
            Some(1) if Self::has_cancel_rows(&stdout) => (!pending).then_some(true),
            // 8 is `gh`'s "checks still pending".
            Some(8) => None,
            // "No checks reported" (a repository with no CI, or a workflow the
            // pull request does not match) is its own answer: nothing failed,
            // so it is never read as red.
            Some(1) if stderr.to_ascii_lowercase().contains("no checks reported") => None,
            // Anything else (auth, network, a killed call) is an error: it is
            // not a verdict about the checks.
            _ => {
                return Err(ForgeError::Failed {
                    args,
                    code: output.status.code(),
                    stderr: stderr.trim().to_string(),
                });
            }
        };
        Ok((verdict, failed, detail))
    }

    /// Whether any row of `gh pr checks` output is still pending or running.
    fn has_pending_rows(stdout: &str) -> bool {
        stdout.lines().any(|line| {
            line.split('\t').nth(1).is_some_and(|state| {
                ["pending", "queued", "in_progress", "waiting"]
                    .iter()
                    .any(|s| state.trim().eq_ignore_ascii_case(s))
            })
        })
    }

    /// Whether any row of `gh pr checks` output is a cancelled run.
    fn has_cancel_rows(stdout: &str) -> bool {
        Self::rows_in_state(stdout, &["cancel", "cancelled"])
            .next()
            .is_some()
    }

    /// Whether a check has a cancelled run and no other run that finished.
    fn has_unanswered_cancel(stdout: &str) -> bool {
        Self::rows_in_state(stdout, &["cancel", "cancelled"]).any(|name| {
            !Self::rows_in_state(
                stdout,
                &["pass", "success", "fail", "failure", "error", "timed_out"],
            )
            .any(|other| other == name)
        })
    }

    /// The names of the `gh pr checks` rows whose state is one of `states`.
    fn rows_in_state<'a>(stdout: &'a str, states: &'a [&str]) -> impl Iterator<Item = &'a str> {
        stdout.lines().filter_map(move |line| {
            let mut cells = line.split('\t');
            let name = cells.next()?.trim();
            let state = cells.next()?.trim();
            states
                .iter()
                .any(|s| state.eq_ignore_ascii_case(s))
                .then_some(name)
        })
    }

    /// The link of the check named `check` on pull request `number`.
    fn check_link(&self, number: u64, check: &str) -> Result<Option<String>, ForgeError> {
        let args = vec![
            "pr".to_string(),
            "checks".to_string(),
            number.to_string(),
            "--json".to_string(),
            "name,link".to_string(),
        ];
        let text = self.run(&args)?;
        let value: Value = self.parse(&text, "pr checks")?;
        Ok(value.as_array().into_iter().flatten().find_map(|row| {
            (row.get("name")?.as_str()? == check)
                .then(|| row.get("link")?.as_str().map(str::to_string))?
        }))
    }

    /// The names in the rows of `gh pr checks` output whose state is a failure.
    fn failed_rows(stdout: &str) -> Vec<String> {
        let mut names: Vec<String> = stdout
            .lines()
            .filter_map(|line| {
                let mut cells = line.split('\t');
                let name = cells.next()?.trim();
                let state = cells.next()?.trim();
                (!name.is_empty()
                    && ["fail", "failure", "error", "timed_out"]
                        .iter()
                        .any(|bad| state.eq_ignore_ascii_case(bad)))
                .then(|| name.to_string())
            })
            .collect();
        // One check with two runs is one failure, not two.
        names.sort();
        names.dedup();
        names
    }

    /// Parses one JSON answer, naming what it was for.
    fn parse(&self, text: &str, what: &str) -> Result<Value, ForgeError> {
        serde_json::from_str(text).map_err(|err| ForgeError::Parse {
            what: what.to_string(),
            detail: format!("{err}: {text}"),
        })
    }

    /// The newest pull request in `state` whose head is `head`.
    fn first_pr(&self, head: &str, state: &str) -> Result<Option<Pr>, ForgeError> {
        let mut args = vec![
            "pr".to_string(),
            "list".to_string(),
            "--head".to_string(),
            head.to_string(),
            "--state".to_string(),
            state.to_string(),
        ];
        if state != "open" {
            args.extend(["--limit".to_string(), "1".to_string()]);
        }
        args.extend(["--json".to_string(), "number,url".to_string()]);
        let text = self.run(&args)?;
        let value = self.parse(&text, "pr list")?;
        let found = match value.as_array().and_then(|rows| rows.first()) {
            Some(row) => row.clone(),
            None => return Ok(None),
        };
        let number = found.get("number").and_then(Value::as_u64);
        let number = number.ok_or_else(|| ForgeError::Parse {
            what: String::from("field number"),
            detail: found.to_string(),
        })?;
        Ok(Some(Pr {
            number,
            url: self.text(&found, "url")?,
            head: head.to_string(),
        }))
    }

    /// One string field of a JSON object.
    fn text(&self, value: &Value, key: &str) -> Result<String, ForgeError> {
        match value.get(key).and_then(Value::as_str) {
            Some(text) => Ok(text.to_string()),
            None => Err(ForgeError::Parse {
                what: format!("field {key}"),
                detail: value.to_string(),
            }),
        }
    }

    /// The number in a pull request URL, which is the number `gh` created.
    fn number_from_url(url: &str) -> Result<u64, ForgeError> {
        url.rsplit('/')
            .next()
            .and_then(|tail| tail.parse::<u64>().ok())
            .ok_or_else(|| ForgeError::Parse {
                what: String::from("pull request number in the url"),
                detail: url.to_string(),
            })
    }
}

impl Forge for GhForge {
    fn merged_heads(&self) -> Result<MergedHeads, ForgeError> {
        let args: Vec<String> = [
            "pr",
            "list",
            "--state",
            "merged",
            "--limit",
            "5000",
            "--json",
            "headRefName,headRefOid",
        ]
        .iter()
        .map(|arg| (*arg).to_string())
        .collect();
        let text = self.run(&args)?;
        let value = self.parse(&text, "pr list --state merged")?;
        let mut heads = MergedHeads::new();
        for row in value.as_array().into_iter().flatten() {
            let name = self.text(row, "headRefName")?;
            let oid = self.text(row, "headRefOid")?;
            heads.entry(name).or_default().insert(oid);
        }
        Ok(heads)
    }

    fn newest(&self, head: &str) -> Result<Option<PrLook>, ForgeError> {
        let args = vec![
            "pr".to_string(),
            "list".to_string(),
            "--head".to_string(),
            head.to_string(),
            "--state".to_string(),
            "all".to_string(),
            "--limit".to_string(),
            "1".to_string(),
            "--json".to_string(),
            "url,state".to_string(),
        ];
        let text = self.run(&args)?;
        let value = self.parse(&text, "pr list")?;
        let Some(found) = value.as_array().and_then(|rows| rows.first()) else {
            return Ok(None);
        };
        let open = matches!(found.get("state"), Some(Value::String(state)) if state == "OPEN");
        Ok(Some(PrLook {
            url: self.text(found, "url")?,
            open,
        }))
    }

    fn open_base(&self, head: &str) -> Result<Option<String>, ForgeError> {
        let args = vec![
            "pr".to_string(),
            "list".to_string(),
            "--head".to_string(),
            head.to_string(),
            "--state".to_string(),
            "open".to_string(),
            "--json".to_string(),
            "baseRefName".to_string(),
        ];
        let text = self.run(&args)?;
        let value = self.parse(&text, "pr list")?;
        let Some(found) = value.as_array().and_then(|rows| rows.first()) else {
            return Ok(None);
        };
        Ok(Some(self.text(found, "baseRefName")?))
    }

    fn find_open(&self, head: &str) -> Result<Option<Pr>, ForgeError> {
        self.first_pr(head, "open")
    }

    fn find_merged(&self, head: &str) -> Result<Option<Pr>, ForgeError> {
        self.first_pr(head, "merged")
    }

    fn create(
        &self,
        base: &str,
        head: &str,
        title: &str,
        body_file: &Path,
    ) -> Result<Pr, ForgeError> {
        let args = vec![
            "pr".to_string(),
            "create".to_string(),
            "--base".to_string(),
            base.to_string(),
            "--head".to_string(),
            head.to_string(),
            "--title".to_string(),
            title.to_string(),
            "--body-file".to_string(),
            body_file.display().to_string(),
        ];
        let url = self.run(&args)?;
        Ok(Pr {
            number: Self::number_from_url(&url)?,
            url,
            head: head.to_string(),
        })
    }

    fn edit_body(&self, number: u64, body_file: &Path) -> Result<(), ForgeError> {
        let args = vec![
            "pr".to_string(),
            "edit".to_string(),
            number.to_string(),
            "--body-file".to_string(),
            body_file.display().to_string(),
        ];
        self.run(&args).map(|_| ())
    }

    fn status(&self, number: u64) -> Result<PrStatus, ForgeError> {
        let (approved, merged, head_sha, conflicting, rollup) = self.view(number)?;
        let (checks_passed, mut checks_detail) = match rollup {
            Some(read) => read,
            None => {
                let (verdict, _, detail) = self.checks(number)?;
                (verdict, detail)
            }
        };
        checks_detail.conflicting = conflicting;
        Ok(PrStatus {
            approved,
            checks_passed,
            merged,
            head_sha,
            checks_detail,
        })
    }

    fn merge(&self, number: u64, head_sha: &str) -> Result<(), ForgeError> {
        let args = vec![
            "pr".to_string(),
            "merge".to_string(),
            number.to_string(),
            "--squash".to_string(),
            "--match-head-commit".to_string(),
            head_sha.to_string(),
        ];
        self.run(&args).map(|_| ())
    }

    fn merge_admin(&self, number: u64, head_sha: &str) -> Result<(), ForgeError> {
        let args = vec![
            "pr".to_string(),
            "merge".to_string(),
            number.to_string(),
            "--squash".to_string(),
            "--admin".to_string(),
            "--match-head-commit".to_string(),
            head_sha.to_string(),
        ];
        self.run(&args).map(|_| ())
    }

    fn approve(&self, number: u64) -> Result<Approval, ForgeError> {
        let args = vec![
            "pr".to_string(),
            "review".to_string(),
            number.to_string(),
            "--approve".to_string(),
        ];
        match self.run(&args) {
            Ok(_) => Ok(Approval::Approved),
            Err(ForgeError::Failed { stderr, .. })
                if stderr.to_lowercase().contains("own pull request") =>
            {
                Ok(Approval::OwnPullRequest)
            }
            Err(err) => Err(err),
        }
    }

    fn mergeable(&self, number: u64) -> Result<Option<bool>, ForgeError> {
        let args = vec![
            "pr".to_string(),
            "view".to_string(),
            number.to_string(),
            "--json".to_string(),
            "mergeable,mergeStateStatus".to_string(),
        ];
        let text = self.run(&args)?;
        let value: Value = self.parse(&text, "pr view mergeable")?;
        let state = value.get("mergeStateStatus").and_then(Value::as_str);
        Ok(match value.get("mergeable").and_then(Value::as_str) {
            Some("CONFLICTING") => Some(false),
            // A dirty merge state is a conflict even when `mergeable` lags.
            _ if state == Some("DIRTY") => Some(false),
            Some("MERGEABLE") => Some(true),
            _ => None,
        })
    }

    fn failing_checks(&self, number: u64) -> Result<Vec<String>, ForgeError> {
        // The names come from the same rollup the verdict was read from, so a
        // red verdict is not left with "none was named"; `gh pr checks` is the
        // fallback for a reply without a rollup.
        let text = self.run(&[
            "pr".to_string(),
            "view".to_string(),
            number.to_string(),
            "--json".to_string(),
            "statusCheckRollup".to_string(),
        ])?;
        let value: Value = self.parse(&text, "pr view")?;
        if let Some(rows) = value.get("statusCheckRollup").and_then(Value::as_array) {
            let names = Self::rollup_summary(rows).1;
            if !names.is_empty() {
                return Ok(names);
            }
        }
        Ok(self.checks(number)?.1)
    }

    fn rate_limit_reset(&self) -> Option<u64> {
        // `gh api rate_limit` is free: it never counts against the limit.
        let args = ["api", "rate_limit", "--jq"]
            .map(String::from)
            .into_iter()
            .chain([String::from(
                "[.resources[] | select(.remaining == 0) | .reset] | max // empty",
            )])
            .collect::<Vec<_>>();
        self.run(&args).ok()?.trim().parse().ok()
    }

    fn failure_log(&self, number: u64, check: &str) -> Result<String, ForgeError> {
        let Some(run_id) = self
            .check_link(number, check)?
            .and_then(|link| Self::run_id_from_link(&link))
        else {
            return Ok(String::new());
        };
        let args = vec![
            "run".to_string(),
            "view".to_string(),
            run_id,
            "--log-failed".to_string(),
        ];
        Ok(Self::tail_lines(&self.run(&args)?, Self::LOG_TAIL_LINES))
    }

    fn failure_link(&self, number: u64, check: &str) -> Result<Option<String>, ForgeError> {
        self.check_link(number, check)
    }

    fn rerun_cancelled(&self, number: u64) -> Result<Vec<String>, ForgeError> {
        let args = vec![
            "pr".to_string(),
            "checks".to_string(),
            number.to_string(),
            "--json".to_string(),
            "name,state,link".to_string(),
        ];
        let text = self.run(&args)?;
        let value: Value = self.parse(&text, "pr checks")?;
        let rows = value.as_array().cloned().unwrap_or_default();
        let state = |row: &Value| {
            row.get("state")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        let name = |row: &Value| {
            row.get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        // Only a check with no other run beside the cancelled one: a cancel
        // that a newer run replaced is the forge's own supersede, not a stall.
        let mut names: Vec<(String, String)> = Vec::new();
        for row in &rows {
            if !state(row).starts_with("cancel") {
                continue;
            }
            let check = name(row);
            if rows
                .iter()
                .any(|other| name(other) == check && !state(other).starts_with("cancel"))
            {
                continue;
            }
            if let Some(run) = row
                .get("link")
                .and_then(Value::as_str)
                .and_then(Self::run_id_from_link)
            {
                names.push((run, check));
            }
        }
        names.sort();
        names.dedup();
        let mut reran: Vec<String> = Vec::new();
        let mut done: BTreeSet<String> = BTreeSet::new();
        for (run, check) in names {
            if done.insert(run.clone()) {
                self.run(&["run".to_string(), "rerun".to_string(), run])?;
            }
            reran.push(check);
        }
        reran.sort();
        reran.dedup();
        Ok(reran)
    }

    fn close(&self, number: u64, comment: &str) -> Result<(), ForgeError> {
        let args = vec![
            "pr".to_string(),
            "close".to_string(),
            number.to_string(),
            "--comment".to_string(),
            comment.to_string(),
        ];
        self.run(&args).map(|_| ())
    }
}

/// Whether a forge client's complaint says GitHub's API rate limit is spent.
///
/// Recognised from the words "rate limit", an HTTP 429, "too many requests",
/// abuse detection, or an HTTP 403 that talks of a limit or a retry.
pub fn is_rate_limited(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    s.contains("rate limit")
        || s.contains("http 429")
        || s.contains("too many requests")
        || s.contains("abuse detection")
        || (s.contains("http 403")
            && (s.contains("limit") || s.contains("abuse") || s.contains("retry")))
}

#[cfg(any(test, debug_assertions))]
/// A forge that records what it was asked and answers from a script.
///
/// Tests use it in two shapes. In-process, [`FakeForge::new`] starts empty and
/// [`FakeForge::calls`] is the record. Across processes — the CLI integration
/// tests drive the real binary — [`FakeForge::from_script`] reads its answers
/// from a JSON file and appends every call to `<script>.calls`, so the test can
/// script a status before each invocation and read what was asked afterwards.
#[derive(Debug)]
pub struct FakeForge {
    /// What the fake knows and what it has been asked.
    state: RefCell<FakeState>,
    /// Where calls are appended, when the fake is shared with another process.
    journal: Option<PathBuf>,
}

#[cfg(any(test, debug_assertions))]
/// The whole state of a [`FakeForge`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct FakeState {
    /// The pull requests `find_open` may answer with.
    open: Vec<Pr>,
    /// The merged pull requests `find_merged` may answer with.
    merged_prs: Vec<Pr>,
    /// The base branch `open_base` answers with, per head branch.
    bases: BTreeMap<String, String>,
    /// The status `status` answers with, per number.
    statuses: BTreeMap<u64, PrStatus>,
    /// Every call made, in order.
    calls: Vec<String>,
    /// The number the next `create` uses.
    next_number: u64,
    /// The URL the next `create` answers with, when the script sets one.
    create_url: Option<String>,
    /// True when `merge` must fail, standing in for a forge that refuses.
    merge_fails: bool,
    plain_merge_fails: bool,
    admin_merge_fails: bool,
    /// True when `merge` leaves the pull request unmerged, standing in for a
    /// forge that accepted the call without merging anything.
    merge_silent: bool,
    /// The pull requests the forge reports as conflicting with their base.
    conflicting: BTreeSet<u64>,
    /// The failed checks `failing_checks` lists per pull request, each with the
    /// log tail `failure_log` answers.
    failing: BTreeMap<u64, Vec<(String, String)>>,
    /// What `newest` answers with, when the script sets one.
    newest: Option<PrLook>,
    /// A pull request a rival opens in the moment between `find_open` and
    /// `create`: `create` then fails as the forge does ("already exists") and
    /// the pull request is open from then on.
    rival: Option<Pr>,
    /// The branches `invalidate` was told were pushed.
    invalidated: Vec<String>,
    /// What `merged_heads` answers with.
    merged: MergedHeads,
    /// True when `merged_heads` must fail, standing in for a forge that is down.
    merged_fails: bool,
    /// What `approve` answers with: `None` means the forge refuses.
    approval: Option<Approval>,
}

#[cfg(any(test, debug_assertions))]
impl Default for FakeState {
    fn default() -> Self {
        Self {
            open: Vec::new(),
            merged_prs: Vec::new(),
            bases: BTreeMap::new(),
            statuses: BTreeMap::new(),
            calls: Vec::new(),
            next_number: 1,
            create_url: None,
            merge_fails: false,
            plain_merge_fails: false,
            admin_merge_fails: false,
            merge_silent: false,
            conflicting: BTreeSet::new(),
            failing: BTreeMap::new(),
            newest: None,
            rival: None,
            invalidated: Vec::new(),
            merged: MergedHeads::new(),
            merged_fails: false,
            approval: Some(Approval::Approved),
        }
    }
}

#[cfg(any(test, debug_assertions))]
impl FakeForge {
    /// A scripted forge with no answers: every status is refused-looking.
    pub fn new() -> Self {
        Self {
            state: RefCell::new(FakeState::default()),
            journal: None,
        }
    }

    /// Scripts a plain merge to be refused (as branch protection does) while an
    /// admin merge still goes through, unless `admin_too` refuses that as well.
    pub fn refuse_plain_merge(&self, admin_too: bool) {
        let mut state = self.state.borrow_mut();
        state.plain_merge_fails = true;
        state.admin_merge_fails = admin_too;
    }

    /// Scripts what `approve` answers with; `None` makes the forge refuse.
    pub fn set_approval(&self, approval: Option<Approval>) {
        self.state.borrow_mut().approval = approval;
    }

    /// A forge scripted by the JSON file at `path`, journalling beside it.
    ///
    /// The script holds `open`, `status`, `next_number` and `create_url`; every
    /// call is appended to `<path>.calls`, one line each.
    pub fn from_script(path: &Path) -> Result<Self, ForgeError> {
        let text = std::fs::read_to_string(path).map_err(|source| ForgeError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let value: Value = serde_json::from_str(&text).map_err(|err| ForgeError::Parse {
            what: format!("script {}", path.display()),
            detail: err.to_string(),
        })?;
        let forge = Self {
            state: RefCell::new(Self::state_from(&value)?),
            journal: Some(PathBuf::from(format!("{}.calls", path.display()))),
        };
        Ok(forge)
    }

    /// Builds the state a script holds.
    fn state_from(value: &Value) -> Result<FakeState, ForgeError> {
        let mut state = FakeState::default();
        if let Some(rows) = value.get("open").and_then(Value::as_array) {
            for row in rows {
                state.open.push(Self::pr_from(row)?);
            }
        }
        if let Some(rows) = value.get("merged_prs").and_then(Value::as_array) {
            for row in rows {
                state.merged_prs.push(Self::pr_from(row)?);
            }
        }
        if let Some(rows) = value.get("status").and_then(Value::as_array) {
            for row in rows {
                let number = row.get("number").and_then(Value::as_u64);
                let number = number.ok_or_else(|| ForgeError::Parse {
                    what: String::from("script row number"),
                    detail: row.to_string(),
                })?;
                if row.get("mergeable").and_then(Value::as_bool) == Some(false) {
                    state.conflicting.insert(number);
                }
                state.statuses.insert(number, Self::status_from(row)?);
            }
        }
        if let Some(next) = value.get("next_number").and_then(Value::as_u64) {
            state.next_number = next;
        }
        if let Some(url) = value.get("create_url").and_then(Value::as_str) {
            state.create_url = Some(url.to_string());
        }
        if let Some(fails) = value.get("merge_fails").and_then(Value::as_bool) {
            state.merge_fails = fails;
        }
        Ok(state)
    }

    /// One pull request out of a script row.
    fn pr_from(row: &Value) -> Result<Pr, ForgeError> {
        let number = row.get("number").and_then(Value::as_u64);
        let number = number.ok_or_else(|| ForgeError::Parse {
            what: String::from("script row number"),
            detail: row.to_string(),
        })?;
        Ok(Pr {
            number,
            url: Self::text_from(row, "url")?,
            head: Self::text_from(row, "head")?,
        })
    }

    /// One status out of a script row; a missing `checks_passed` means running.
    fn status_from(row: &Value) -> Result<PrStatus, ForgeError> {
        Ok(PrStatus {
            approved: row
                .get("approved")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            checks_passed: row.get("checks_passed").and_then(Value::as_bool),
            merged: row.get("merged").and_then(Value::as_bool).unwrap_or(false),
            head_sha: Self::text_from(row, "head_sha")?,
            checks_detail: Default::default(),
        })
    }

    /// One string field of a script row.
    fn text_from(row: &Value, key: &str) -> Result<String, ForgeError> {
        match row.get(key).and_then(Value::as_str) {
            Some(text) => Ok(text.to_string()),
            None => Err(ForgeError::Parse {
                what: format!("script field {key}"),
                detail: row.to_string(),
            }),
        }
    }

    /// The branches `invalidate` was told about, in order.
    pub fn invalidated(&self) -> Vec<String> {
        self.state.borrow().invalidated.clone()
    }

    /// Every call made so far, in order.
    pub fn calls(&self) -> Vec<String> {
        self.state.borrow().calls.clone()
    }

    /// Makes every `merge` fail, as a forge that refused would.
    pub fn refuse_merges(&self) {
        self.state.borrow_mut().merge_fails = true;
    }

    /// Makes every `merge` succeed without merging, as a forge that accepted
    /// the call and did nothing would. It is how a caller's check that the
    /// merge settled gets tested.
    pub fn silence_merges(&self) {
        self.state.borrow_mut().merge_silent = true;
    }

    /// Makes `mergeable` report pull request `number` as conflicting.
    pub fn set_conflicting(&self, number: u64) {
        self.state.borrow_mut().conflicting.insert(number);
    }

    /// Scripts the status `status` for pull request `number`.
    pub fn set_status(&self, number: u64, status: PrStatus) {
        self.state.borrow_mut().statuses.insert(number, status);
    }

    /// Scripts the failed checks of pull request `number`, as `(name, log tail)`.
    pub fn set_failing(&self, number: u64, checks: Vec<(String, String)>) {
        self.state.borrow_mut().failing.insert(number, checks);
    }

    /// Scripts the base branch of `head`'s open pull request, which `open_base`
    /// answers with.
    pub fn set_open_base(&self, head: &str, base: &str) {
        self.state
            .borrow_mut()
            .bases
            .insert(head.to_string(), base.to_string());
    }

    /// Scripts `pr` as the open pull request `find_open` answers with.
    pub fn add_open(&self, pr: Pr) {
        self.state.borrow_mut().open.push(pr);
    }

    /// Scripts the pull request `newest` answers with (an open, merged or
    /// closed one).
    pub fn set_newest(&self, look: PrLook) {
        self.state.borrow_mut().newest = Some(look);
    }

    /// Scripts a merged pull request whose head branch `head` was at `oid`.
    pub fn add_merged(&self, head: &str, oid: &str) {
        self.state
            .borrow_mut()
            .merged
            .entry(head.to_string())
            .or_default()
            .insert(oid.to_string());
    }

    /// Makes `merged_heads` fail, as a forge that is down would.
    pub fn fail_merged_heads(&self) {
        self.state.borrow_mut().merged_fails = true;
    }

    /// Scripts a rival that opens `pr` just before this forge's next `create`,
    /// so that `create` fails with "already exists".
    pub fn set_rival(&self, pr: Pr) {
        self.state.borrow_mut().rival = Some(pr);
    }

    /// Records one call, in memory and in the journal when there is one.
    fn record(&self, line: String) {
        self.state.borrow_mut().calls.push(line.clone());
        if let Some(journal) = &self.journal {
            let mut text = self.state.borrow().calls.join("\n");
            text.push('\n');
            let _ = std::fs::write(journal, text);
        }
    }
}

#[cfg(any(test, debug_assertions))]
impl Default for FakeForge {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, debug_assertions))]
impl Forge for FakeForge {
    fn merged_heads(&self) -> Result<MergedHeads, ForgeError> {
        let state = self.state.borrow();
        if state.merged_fails {
            return Err(ForgeError::Failed {
                args: vec!["pr".to_string(), "list".to_string()],
                code: Some(1),
                stderr: String::from("the forge is down"),
            });
        }
        Ok(state.merged.clone())
    }

    fn invalidate(&self, head: &str) {
        self.state.borrow_mut().invalidated.push(head.to_string());
    }

    fn newest(&self, head: &str) -> Result<Option<PrLook>, ForgeError> {
        // Not journaled: it is a look, and the landing's call sequence is the
        // thing the tests read.
        let _ = head;
        Ok(self.state.borrow().newest.clone())
    }

    fn open_base(&self, head: &str) -> Result<Option<String>, ForgeError> {
        self.record(format!("open_base {head}"));
        Ok(self.state.borrow().bases.get(head).cloned())
    }

    fn find_merged(&self, head: &str) -> Result<Option<Pr>, ForgeError> {
        self.record(format!("find_merged {head}"));
        let found = self
            .state
            .borrow()
            .merged_prs
            .iter()
            .find(|pr| pr.head == head)
            .cloned();
        Ok(found)
    }

    fn find_open(&self, head: &str) -> Result<Option<Pr>, ForgeError> {
        self.record(format!("find_open {head}"));
        let found = self
            .state
            .borrow()
            .open
            .iter()
            .find(|pr| pr.head == head)
            .cloned();
        Ok(found)
    }

    fn create(
        &self,
        base: &str,
        head: &str,
        title: &str,
        body_file: &Path,
    ) -> Result<Pr, ForgeError> {
        self.record(format!(
            "create {base} {head} {title} {}",
            body_file.display()
        ));
        let mut state = self.state.borrow_mut();
        if let Some(rival) = state.rival.take() {
            state.open.push(rival);
            return Err(ForgeError::Failed {
                args: vec!["pr".to_string(), "create".to_string()],
                code: Some(1),
                stderr: format!("a pull request for branch {head:?} already exists"),
            });
        }
        let number = state.next_number;
        state.next_number += 1;
        let url = match &state.create_url {
            Some(url) => url.clone(),
            None => format!("https://example.invalid/pull/{number}"),
        };
        let number = url
            .rsplit('/')
            .next()
            .and_then(|tail| tail.parse::<u64>().ok())
            .unwrap_or(number);
        let pr = Pr {
            number,
            url,
            head: head.to_string(),
        };
        // A pull request the forge just opened is open: the next look finds it.
        state.open.push(pr.clone());
        Ok(pr)
    }

    fn edit_body(&self, number: u64, body_file: &Path) -> Result<(), ForgeError> {
        self.record(format!("edit_body {number} {}", body_file.display()));
        Ok(())
    }

    fn status(&self, number: u64) -> Result<PrStatus, ForgeError> {
        self.record(format!("status {number}"));
        Ok(self
            .state
            .borrow()
            .statuses
            .get(&number)
            .cloned()
            .unwrap_or(PrStatus {
                approved: false,
                checks_passed: None,
                merged: false,
                head_sha: String::new(),
                checks_detail: Default::default(),
            }))
    }

    fn mergeable(&self, number: u64) -> Result<Option<bool>, ForgeError> {
        self.record(format!("mergeable {number}"));
        Ok(self
            .state
            .borrow()
            .conflicting
            .contains(&number)
            .then_some(false))
    }

    fn failing_checks(&self, number: u64) -> Result<Vec<String>, ForgeError> {
        self.record(format!("failing_checks {number}"));
        Ok(self
            .state
            .borrow()
            .failing
            .get(&number)
            .map(|rows| rows.iter().map(|(name, _)| name.clone()).collect())
            .unwrap_or_default())
    }

    fn failure_log(&self, number: u64, check: &str) -> Result<String, ForgeError> {
        self.record(format!("failure_log {number} {check}"));
        Ok(self
            .state
            .borrow()
            .failing
            .get(&number)
            .and_then(|rows| rows.iter().find(|(name, _)| name == check))
            .map(|(_, log)| log.clone())
            .unwrap_or_default())
    }

    fn rerun_cancelled(&self, number: u64) -> Result<Vec<String>, ForgeError> {
        self.record(format!("rerun_cancelled {number}"));
        Ok(self
            .state
            .borrow()
            .statuses
            .get(&number)
            .map(|status| status.checks_detail.cancelled.clone())
            .unwrap_or_default())
    }

    fn failure_link(&self, number: u64, check: &str) -> Result<Option<String>, ForgeError> {
        self.record(format!("failure_link {number} {check}"));
        // The fake's run link is derived from the pull request and the check.
        Ok(self
            .state
            .borrow()
            .failing
            .get(&number)
            .is_some_and(|rows| rows.iter().any(|(name, _)| name == check))
            .then(|| format!("https://example.invalid/actions/runs/{number}")))
    }

    fn close(&self, number: u64, comment: &str) -> Result<(), ForgeError> {
        self.record(format!("close {number} {comment}"));
        let mut state = self.state.borrow_mut();
        state.open.retain(|pr| pr.number != number);
        Ok(())
    }

    fn merge_admin(&self, number: u64, head_sha: &str) -> Result<(), ForgeError> {
        self.record(format!("merge-admin {number} {head_sha}"));
        if self.state.borrow().admin_merge_fails {
            return Err(ForgeError::Failed {
                args: vec!["pr".to_string(), "merge".to_string(), number.to_string()],
                code: Some(1),
                stderr: "the forge refused the admin merge".to_string(),
            });
        }
        self.state.borrow_mut().plain_merge_fails = false;
        self.merge(number, head_sha)
    }

    fn approve(&self, number: u64) -> Result<Approval, ForgeError> {
        self.record(format!("approve {number}"));
        let approval = self.state.borrow().approval;
        approval.ok_or_else(|| ForgeError::Failed {
            args: vec!["pr".to_string(), "review".to_string(), number.to_string()],
            code: Some(1),
            stderr: "the forge refused the review".to_string(),
        })
    }

    fn merge(&self, number: u64, head_sha: &str) -> Result<(), ForgeError> {
        self.record(format!("merge {number} {head_sha}"));
        let mut state = self.state.borrow_mut();
        if state.merge_fails || state.plain_merge_fails {
            return Err(ForgeError::Failed {
                args: vec![
                    "pr".to_string(),
                    "merge".to_string(),
                    number.to_string(),
                    head_sha.to_string(),
                ],
                code: Some(1),
                stderr: "the forge refused the merge".to_string(),
            });
        }
        // A real merge moves the pull request to merged; the status keeps the
        // head it was reported at, which is the commit that landed.
        if !state.merge_silent
            && let Some(status) = state.statuses.get_mut(&number)
        {
            status.merged = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rate_limit_is_read_from_http_429_and_403_text() {
        assert!(is_rate_limited("API rate limit exceeded"));
        assert!(is_rate_limited("gh: HTTP 429: Too Many Requests"));
        assert!(is_rate_limited(
            "HTTP 403: You have exceeded a secondary limit"
        ));
        assert!(!is_rate_limited("HTTP 403: Resource not accessible"));
        assert!(!is_rate_limited("no checks reported"));
    }

    /// A directory holding a fake `gh` and the files that script its answers.
    struct Script {
        /// Keeps the directory alive.
        _temp: tempfile::TempDir,
        /// Where the script and its answers live.
        dir: PathBuf,
    }

    impl Script {
        /// Writes a fake `gh`, with the given `pr checks` exit code.
        fn new(checks_exit: &str) -> Script {
            let temp = match tempfile::tempdir() {
                Ok(temp) => temp,
                Err(err) => panic!("tempdir: {err}"),
            };
            let dir = temp.path().to_path_buf();
            let forge = Script { _temp: temp, dir };
            forge.write(
                "list.json",
                "[{\"number\":7,\"url\":\"https://example.invalid/pull/7\"}]",
            );
            forge.write(
                "view.json",
                "{\"reviewDecision\":\"APPROVED\",\"state\":\"OPEN\",\"headRefOid\":\"abc1234\"}",
            );
            forge.write("checks_exit", checks_exit);
            let body = "\
                #!/bin/sh\n\
                dir=$(dirname \"$0\")\n\
                echo \"$*\" >> \"$dir/calls\"\n\
                echo \"${GH_TOKEN:-}\" >> \"$dir/tokens\"\n\
                case \"$2\" in\n\
                  token) if [ \"$4\" = nobody ]; then echo 'no oauth token found for nobody' >&2; exit 1; fi; echo \"tok-$4\" ;;\n\
                  list) cat \"$dir/list.json\" ;;\n\
                  create) echo 'https://example.invalid/pull/8' ;;\n\
                  view) cat \"$dir/view.json\" ;;\n\
                  checks) cat \"$dir/checks.txt\" 2>/dev/null; cat \"$dir/checks_err\" >&2 2>/dev/null; exit \"$(cat \"$dir/checks_exit\")\" ;;\n\
                  review) if [ -f \"$dir/own\" ]; then echo 'GraphQL: Can not approve your own pull request' >&2; exit 1; fi; if [ -f \"$dir/deny\" ]; then echo 'HTTP 403: Resource not accessible' >&2; exit 1; fi; exit 0 ;;\n\
                  edit|merge) exit 0 ;;\n\
                  *) echo 'unknown verb' >&2; exit 3 ;;\n\
                esac\n";
            forge.write_script("gh", body);
            forge
        }

        /// Writes one answer file.
        fn write(&self, name: &str, body: &str) {
            let path = self.dir.join(name);
            if let Err(err) = std::fs::write(&path, body) {
                panic!("write {}: {err}", path.display());
            }
        }

        /// Writes an executable stand-in through a temporary name beside it and
        /// a rename, so the path a test runs is never open for writing.
        fn write_script(&self, name: &str, body: &str) {
            let path = self.dir.join(name);
            let temp = self.dir.join(format!("{name}.tmp"));
            if let Err(err) = std::fs::write(&temp, body) {
                panic!("write {}: {err}", temp.display());
            }
            let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            if let Err(err) = std::fs::set_permissions(&temp, mode) {
                panic!("chmod {}: {err}", temp.display());
            }
            if let Err(err) = std::fs::rename(&temp, &path) {
                panic!("rename {} into place: {err}", path.display());
            }
        }

        /// A forge that runs this script.
        fn forge(&self) -> Result<GhForge, ForgeError> {
            let path = self.dir.join("gh");
            let program = match path.to_str() {
                Some(text) => text,
                None => panic!("the script path is not text"),
            };
            Ok(GhForge::with_program(&self.dir, program))
        }

        /// Everything the fake `gh` was called with, one call per line.
        fn calls(&self) -> String {
            match std::fs::read_to_string(self.dir.join("calls")) {
                Ok(text) => text,
                Err(err) => panic!("read the call log: {err}"),
            }
        }
    }

    /// The `GH_TOKEN` each fake `gh` call saw, one line per call.
    fn tokens(script: &Script) -> String {
        std::fs::read_to_string(script.dir.join("tokens")).unwrap_or_default()
    }

    #[test]
    fn a_pinned_account_passes_its_token_to_every_call_and_fetches_it_once() {
        let script = Script::new("0");
        let forge = match script.forge() {
            Ok(forge) => forge.with_user("alice"),
            Err(err) => panic!("forge: {err}"),
        };
        if let Err(err) = forge.find_open("b") {
            panic!("find_open: {err}");
        }
        if let Err(err) = forge.status(7) {
            panic!("status: {err}");
        }
        let calls = script.calls();
        assert_eq!(
            calls.matches("auth token -u alice").count(),
            1,
            "one fetch: {calls}"
        );
        let tokens = tokens(&script);
        // The fetch itself ran without a token; every later call saw alice's.
        let seen: Vec<&str> = tokens.lines().skip(1).collect();
        assert!(
            seen.len() >= 2 && seen.iter().all(|t| *t == "tok-alice"),
            "{tokens}"
        );
        assert!(!format!("{forge:?}").contains("tok-alice"), "never printed");
    }

    #[test]
    fn an_unpinned_forge_leaves_the_environment_alone() {
        let script = Script::new("0");
        let forge = match script.forge() {
            Ok(forge) => forge,
            Err(err) => panic!("forge: {err}"),
        };
        if let Err(err) = forge.find_open("b") {
            panic!("find_open: {err}");
        }
        assert!(!script.calls().contains("auth token"), "{}", script.calls());
    }

    #[test]
    fn a_pinned_account_with_no_token_fails_naming_the_account() {
        let script = Script::new("0");
        let forge = match script.forge() {
            Ok(forge) => forge.with_user("nobody"),
            Err(err) => panic!("forge: {err}"),
        };
        match forge.find_open("b") {
            Err(ForgeError::Failed { stderr, .. }) => {
                assert!(stderr.contains("nobody"), "{stderr}");
                assert!(stderr.contains("no oauth token"), "{stderr}");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
        assert!(!script.calls().contains("pr list"), "no forge call ran");
    }

    fn status_of(script: &Script) -> PrStatus {
        match script.forge().and_then(|forge| forge.status(7)) {
            Ok(status) => status,
            Err(err) => panic!("status: {err}"),
        }
    }

    #[test]
    fn find_open_reads_the_first_open_pull_request() {
        let script = Script::new("0");
        let found = match script
            .forge()
            .and_then(|forge| forge.find_open("shprd/r1/int"))
        {
            Ok(found) => found,
            Err(err) => panic!("find_open: {err}"),
        };
        assert_eq!(
            found,
            Some(Pr {
                number: 7,
                url: "https://example.invalid/pull/7".to_string(),
                head: "shprd/r1/int".to_string(),
            })
        );
        assert!(
            script
                .calls()
                .contains("pr list --head shprd/r1/int --state open --json number,url"),
            "{}",
            script.calls()
        );
    }

    #[test]
    fn find_open_with_no_rows_is_none() {
        let script = Script::new("0");
        script.write("list.json", "[]");
        let found = match script
            .forge()
            .and_then(|forge| forge.find_open("shprd/r1/int"))
        {
            Ok(found) => found,
            Err(err) => panic!("find_open: {err}"),
        };
        assert_eq!(found, None);
    }

    #[test]
    fn create_reads_the_number_out_of_the_url() {
        let script = Script::new("0");
        let body = script.dir.join("body.md");
        let created = script
            .forge()
            .and_then(|forge| forge.create("main", "shprd/r1/int", "run t1", body.as_path()));
        let created = match created {
            Ok(created) => created,
            Err(err) => panic!("create: {err}"),
        };
        assert_eq!(created.number, 8);
        assert_eq!(created.url, "https://example.invalid/pull/8");
        let calls = script.calls();
        assert!(
            calls.contains("pr create --base main --head shprd/r1/int"),
            "{calls}"
        );
        assert!(calls.contains("--title run t1 --body-file"), "{calls}");
    }

    #[test]
    fn status_reports_approval_head_and_passing_checks() {
        let script = Script::new("0");
        assert_eq!(
            status_of(&script),
            PrStatus {
                approved: true,
                checks_passed: Some(true),
                merged: false,
                head_sha: "abc1234".to_string(),
                checks_detail: Default::default()
            }
        );
    }

    #[test]
    fn a_rollup_names_the_checks_that_never_finished() {
        // NC5: a cancel-only check, a running one and a pending commit status
        // are all "unfinished"; an empty rollup has none to name (the caller
        // reads that as "no checks reported").
        let run = |name: &str, status: &str, conclusion: &str| {
            serde_json::json!({
                "workflowName": "ci", "name": name, "status": status,
                "conclusion": conclusion, "completedAt": "2099-01-01T00:00:00Z",
            })
        };
        let (verdict, failed, unfinished) = GhForge::rollup_full(&[
            run("lint", "COMPLETED", "CANCELLED"),
            run("build", "IN_PROGRESS", ""),
            run("test", "COMPLETED", "SUCCESS"),
            serde_json::json!({"context": "deploy", "state": "PENDING"}),
        ]);
        assert_eq!(verdict, None);
        assert!(failed.is_empty());
        assert_eq!(unfinished, ["build", "deploy", "lint"]);
        let (verdict, _, unfinished) = GhForge::rollup_full(&[]);
        assert_eq!(verdict, None);
        assert!(unfinished.is_empty());
    }

    #[test]
    fn only_a_check_with_nothing_but_cancelled_runs_counts_as_cancelled() {
        let run = |name: &str, status: &str, conclusion: &str| {
            serde_json::json!({
                "workflowName": "ci", "name": name, "status": status,
                "conclusion": conclusion, "completedAt": "2099-01-01T00:00:00Z",
            })
        };
        let cancelled = GhForge::rollup_cancelled(&[
            run("lint", "COMPLETED", "CANCELLED"),
            // Superseded by a passing run: not a stall.
            run("test", "COMPLETED", "CANCELLED"),
            run("test", "COMPLETED", "SUCCESS"),
            // A rerun already in flight.
            run("build", "COMPLETED", "CANCELLED"),
            run("build", "QUEUED", ""),
            // A real failure is not a cancel.
            run("fmt", "COMPLETED", "FAILURE"),
        ]);
        assert_eq!(cancelled, ["lint"]);
        // STALE is the forge's own supersede, not a runner shortage.
        assert!(GhForge::rollup_cancelled(&[run("lint", "COMPLETED", "STALE")]).is_empty());
    }

    #[test]
    fn checks_text_with_a_rerun_in_flight_is_not_cancelled() {
        let script = Script::new("1");
        script.write(
            "checks.txt",
            "test\tcancel\t1m\thttps://x/1\ntest\tpending\t0\thttps://x/2\n",
        );
        assert!(status_of(&script).checks_detail.cancelled.is_empty());
    }

    #[test]
    fn a_check_with_two_failed_runs_is_named_once_and_stale_is_pending() {
        let row = |name: &str, conclusion: &str, at: &str| {
            serde_json::json!({
                "workflowName": "ci", "name": name, "status": "COMPLETED",
                "conclusion": conclusion, "completedAt": at,
            })
        };
        // Two runs of the same check: only the newest counts, and the name is
        // listed once; the verdict and the names come from the same rows.
        let (verdict, names) = GhForge::rollup_summary(&[
            row("lint", "FAILURE", "2099-01-01T00:00:00Z"),
            row("lint", "FAILURE", "2099-01-01T00:05:00Z"),
            row("test", "SUCCESS", "2099-01-01T00:01:00Z"),
        ]);
        assert_eq!(verdict, Some(false));
        assert_eq!(names, vec!["lint".to_string()]);
        // A newer pass clears the older failure.
        let (verdict, names) = GhForge::rollup_summary(&[
            row("lint", "FAILURE", "2099-01-01T00:00:00Z"),
            row("lint", "SUCCESS", "2099-01-01T00:05:00Z"),
        ]);
        assert_eq!((verdict, names), (Some(true), Vec::new()));
        // A stale run is no result: it is pending, as `gh` reads it.
        let (verdict, _) = GhForge::rollup_summary(&[row("lint", "STALE", "2099-01-01T00:00:00Z")]);
        assert_eq!(verdict, None);
    }

    #[test]
    fn pending_checks_are_no_verdict_and_failed_checks_are_a_failure() {
        let pending = Script::new("8");
        assert_eq!(status_of(&pending).checks_passed, None, "exit 8 is pending");
        let failed = Script::new("1");
        failed.write("checks.txt", "lint\tfail\t2s\thttps://x/2\n");
        assert_eq!(status_of(&failed).checks_passed, Some(false));
    }

    #[test]
    fn no_checks_is_no_verdict_and_any_other_failure_is_an_error() {
        let none = Script::new("1");
        none.write("checks_err", "no checks reported on the 'shprd/x' branch\n");
        assert_eq!(status_of(&none).checks_passed, None, "no CI is not red");
        let broken = Script::new("1");
        broken.write("checks_err", "HTTP 502: bad gateway\n");
        assert!(broken.forge().and_then(|f| f.status(7)).is_err());
        let silent = Script::new("1");
        assert!(
            silent.forge().and_then(|f| f.status(7)).is_err(),
            "exit 1 with no rows and no words is not a verdict"
        );
    }

    /// Writes a `pr view` answer whose rollup holds `rows`.
    fn rollup(script: &Script, rows: &str) {
        script.write(
            "view.json",
            &format!(
                "{{\"reviewDecision\":\"APPROVED\",\"state\":\"OPEN\",\"headRefOid\":\"abc1234\",\"statusCheckRollup\":[{rows}]}}"
            ),
        );
    }

    /// One check-run row of a rollup.
    fn run_row(status: &str, conclusion: &str, at: &str) -> String {
        format!(
            "{{\"name\":\"test\",\"workflowName\":\"ci\",\"status\":\"{status}\",\"conclusion\":\"{conclusion}\",\"completedAt\":\"{at}\"}}"
        )
    }

    #[test]
    fn status_reads_conflicting_from_the_same_view_call() {
        let cases = [
            ("CONFLICTING", "DIRTY", true),
            ("UNKNOWN", "DIRTY", true),
            ("UNKNOWN", "UNKNOWN", false),
            ("MERGEABLE", "CLEAN", false),
        ];
        for (mergeable, state, want) in cases {
            let script = Script::new("0");
            script.write(
                "view.json",
                &format!(
                    "{{\"reviewDecision\":\"APPROVED\",\"state\":\"OPEN\",\"headRefOid\":\"abc1234\",\"statusCheckRollup\":[],\"mergeable\":\"{mergeable}\",\"mergeStateStatus\":\"{state}\"}}"
                ),
            );
            let status = status_of(&script);
            assert_eq!(
                status.checks_detail.conflicting, want,
                "{mergeable}/{state}"
            );
            assert!(status.checks_detail.none_reported);
            assert!(script.calls().contains("mergeable,mergeStateStatus"));
        }
    }

    #[test]
    fn a_cancelled_duplicate_run_beside_a_pass_still_lands() {
        let script = Script::new("0");
        let rows = [
            run_row("COMPLETED", "SUCCESS", "2026-12-01T10:00:00Z"),
            run_row("COMPLETED", "CANCELLED", "2026-12-01T10:05:00Z"),
        ]
        .join(",");
        rollup(&script, &rows);
        assert_eq!(status_of(&script).checks_passed, Some(true));
    }

    #[test]
    fn only_cancelled_or_a_rerun_in_flight_stays_pending() {
        let only = Script::new("0");
        rollup(
            &only,
            &run_row("COMPLETED", "CANCELLED", "2026-12-01T10:05:00Z"),
        );
        assert_eq!(status_of(&only).checks_passed, None);
        let rerun = Script::new("0");
        let rows = [
            run_row("COMPLETED", "SUCCESS", "2026-12-01T10:00:00Z"),
            run_row("IN_PROGRESS", "", ""),
        ]
        .join(",");
        rollup(&rerun, &rows);
        assert_eq!(status_of(&rerun).checks_passed, None);
    }

    #[test]
    fn a_real_failure_fails_even_beside_a_cancelled_run() {
        let script = Script::new("0");
        let rows = [
            run_row("COMPLETED", "FAILURE", "2026-12-01T10:00:00Z"),
            run_row("COMPLETED", "CANCELLED", "2026-12-01T10:05:00Z"),
        ]
        .join(",");
        rollup(&script, &rows);
        assert_eq!(status_of(&script).checks_passed, Some(false));
    }

    #[test]
    fn a_later_pass_after_a_failure_wins() {
        let script = Script::new("0");
        let rows = [
            run_row("COMPLETED", "FAILURE", "2026-12-01T10:00:00Z"),
            run_row("COMPLETED", "SUCCESS", "2026-12-01T10:30:00Z"),
        ]
        .join(",");
        rollup(&script, &rows);
        assert_eq!(status_of(&script).checks_passed, Some(true));
    }

    #[test]
    fn checks_text_with_a_cancelled_duplicate_is_pass_or_pending() {
        let both = Script::new("1");
        both.write(
            "checks.txt",
            "test\tpass\t1m\thttps://x/1\ntest\tcancel\t1m\thttps://x/2\n",
        );
        assert_eq!(status_of(&both).checks_passed, Some(true));
        assert!(
            both.forge()
                .and_then(|f| f.failing_checks(7))
                .is_ok_and(|v| v.is_empty())
        );
        let only = Script::new("1");
        only.write("checks.txt", "test\tcancel\t1m\thttps://x/2\n");
        assert_eq!(status_of(&only).checks_passed, None);
    }

    #[test]
    fn a_pass_with_a_cancelled_duplicate_beside_a_pending_check_is_pending() {
        for code in ["1", "8"] {
            let script = Script::new(code);
            script.write(
                "checks.txt",
                "A\tpass\t1m\thttps://x/1\nA\tcancel\t1m\thttps://x/2\nB\tpending\t0\thttps://x/3\n",
            );
            assert_eq!(status_of(&script).checks_passed, None, "exit {code}");
        }
    }

    const ROWS: &str = "build\tpass\t1m\thttps://x/1\nlint\tfail\t2s\thttps://x/2\ntest\tpending\t0\thttps://x/3\n";

    #[test]
    fn failing_check_names_survive_a_nonzero_exit() {
        for code in ["1", "8"] {
            let script = Script::new(code);
            script.write("checks.txt", ROWS);
            let forge = match script.forge() {
                Ok(forge) => forge,
                Err(err) => panic!("forge: {err}"),
            };
            assert_eq!(forge.failing_checks(7).ok(), Some(vec!["lint".to_string()]));
            // A check still running: not red yet, so no log is fetched early.
            assert_eq!(status_of(&script).checks_passed, None, "exit {code}");
            script.write("checks.txt", ROWS.replace("pending", "pass").as_str());
            assert_eq!(status_of(&script).checks_passed, Some(false), "exit {code}");
        }
    }

    #[test]
    fn pending_rows_without_a_failure_are_no_verdict_and_pass_has_no_failures() {
        let pending = Script::new("8");
        pending.write("checks.txt", "build\tpending\t0\thttps://x/1\n");
        assert_eq!(status_of(&pending).checks_passed, None);
        let pass = Script::new("0");
        pass.write("checks.txt", "build\tpass\t1m\thttps://x/1\n");
        assert_eq!(status_of(&pass).checks_passed, Some(true));
        assert_eq!(
            pass.forge().and_then(|f| f.failing_checks(7)).ok(),
            Some(Vec::new())
        );
    }

    #[test]
    fn mergeable_reads_conflict_clean_and_unknown() {
        let cases = [
            ("CONFLICTING", "DIRTY", Some(false)),
            ("UNKNOWN", "DIRTY", Some(false)),
            ("MERGEABLE", "CLEAN", Some(true)),
            ("UNKNOWN", "UNKNOWN", None),
        ];
        for (mergeable, state, want) in cases {
            let script = Script::new("0");
            script.write(
                "view.json",
                &format!("{{\"mergeable\":\"{mergeable}\",\"mergeStateStatus\":\"{state}\"}}"),
            );
            let got = script.forge().and_then(|f| f.mergeable(7));
            assert_eq!(got.ok(), Some(want), "{mergeable}/{state}");
            assert!(script.calls().contains("mergeable,mergeStateStatus"));
        }
    }

    #[test]
    fn a_merged_and_unapproved_pull_request_reads_as_such() {
        let script = Script::new("0");
        script.write(
            "view.json",
            "{\"reviewDecision\":\"REVIEW_REQUIRED\",\"state\":\"MERGED\",\"headRefOid\":\"fff9999\"}",
        );
        let status = status_of(&script);
        assert!(!status.approved);
        assert!(status.merged);
        assert_eq!(status.head_sha, "fff9999");
    }

    #[test]
    fn edit_and_merge_name_the_pull_request() {
        let script = Script::new("0");
        let body = script.dir.join("body.md");
        let outcome = script.forge().and_then(|forge| {
            forge.edit_body(7, body.as_path())?;
            forge.merge(7, "abc1234")
        });
        assert!(outcome.is_ok(), "edit then merge must both work");
        let calls = script.calls();
        assert!(calls.contains("pr edit 7 --body-file"), "{calls}");
        assert!(
            calls.contains("pr merge 7 --squash --match-head-commit abc1234"),
            "{calls}"
        );
    }

    #[test]
    fn approve_posts_a_review_and_reads_an_own_pull_request_as_such() {
        let script = Script::new("0");
        let forge = match script.forge() {
            Ok(forge) => forge,
            Err(err) => panic!("forge: {err}"),
        };
        assert!(matches!(forge.approve(7), Ok(Approval::Approved)));
        assert!(script.calls().contains("pr review 7 --approve"));
        script.write("own", "");
        assert!(
            matches!(forge.approve(7), Ok(Approval::OwnPullRequest)),
            "an own pull request is not an error"
        );
        if let Err(err) = std::fs::remove_file(script.dir.join("own")) {
            panic!("rm: {err}");
        }
        script.write("deny", "");
        assert!(forge.approve(7).is_err(), "any other refusal is an error");
    }

    #[test]
    fn a_failing_forge_reports_its_exit_code_and_stderr() {
        let script = Script::new("0");
        script.write_script("gh", "#!/bin/sh\necho 'boom' >&2\nexit 3\n");
        let err = match script.forge().and_then(|forge| forge.find_open("a")) {
            Ok(found) => panic!("a failing gh must not answer: {found:?}"),
            Err(err) => err,
        };
        assert!(
            matches!(&err, ForgeError::Failed { code: Some(3), .. }),
            "{err}"
        );
        assert!(err.to_string().contains("boom"), "{err}");
    }

    /// A status a test scripts for the fake.
    fn passed(head: &str) -> PrStatus {
        PrStatus {
            approved: true,
            checks_passed: Some(true),
            merged: false,
            head_sha: head.to_string(),
            checks_detail: Default::default(),
        }
    }

    #[test]
    fn the_fake_records_every_call_and_answers_from_its_script() {
        let forge = FakeForge::new();
        forge.set_status(7, passed("abc1234"));
        let body = Path::new("/tmp/body.md");
        forge.add_open(Pr {
            number: 7,
            url: "https://example.invalid/pull/7".to_string(),
            head: "shprd/r1/int".to_string(),
        });
        let outcome = (|| -> Result<(), ForgeError> {
            let found = forge.find_open("shprd/r1/int")?;
            assert_eq!(found.map(|pr| pr.number), Some(7));
            forge.edit_body(7, body)?;
            let created = forge.create("main", "shprd/r1/int", "run t1", body)?;
            assert_eq!(created.number, 1, "the fake numbers from one");
            assert_eq!(forge.status(7)?, passed("abc1234"));
            forge.merge(7, "abc1234")?;
            Ok(())
        })();
        assert!(outcome.is_ok());
        assert_eq!(
            forge.calls(),
            vec![
                "find_open shprd/r1/int".to_string(),
                "edit_body 7 /tmp/body.md".to_string(),
                "create main shprd/r1/int run t1 /tmp/body.md".to_string(),
                "status 7".to_string(),
                "merge 7 abc1234".to_string(),
            ]
        );
    }

    #[test]
    fn a_scripted_fake_reads_its_answers_and_writes_its_journal() {
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("tempdir: {err}"),
        };
        let path = dir.path().join("forge.json");
        let script = serde_json::json!({
            "open": [{"number": 7, "url": "https://example.invalid/pull/7", "head": "shprd/r1/int"}],
            "status": [{
                "number": 7,
                "approved": false,
                "checks_passed": true,
                "merged": false,
                "head_sha": "abc1234",
            }],
        });
        if let Err(err) = std::fs::write(&path, script.to_string()) {
            panic!("write the script: {err}");
        }
        let forge = match FakeForge::from_script(&path) {
            Ok(forge) => forge,
            Err(err) => panic!("from_script: {err}"),
        };
        let found = match forge.find_open("shprd/r1/int") {
            Ok(found) => found,
            Err(err) => panic!("find_open: {err}"),
        };
        assert_eq!(found.map(|pr| pr.number), Some(7));
        let status = match forge.status(7) {
            Ok(status) => status,
            Err(err) => panic!("status: {err}"),
        };
        assert!(!status.approved);
        assert_eq!(status.checks_passed, Some(true));
        let journal = PathBuf::from(format!("{}.calls", path.display()));
        let text = std::fs::read_to_string(&journal).unwrap_or_default();
        assert!(text.contains("find_open shprd/r1/int"), "{text}");
        assert!(text.contains("status 7"), "{text}");
    }
}
