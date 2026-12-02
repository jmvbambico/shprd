//! Which paths a branch changed, and how much.

use std::path::Path;

use crate::git::{Git, GitError};

/// One file a branch changed, as a diff stat counts it.
///
/// `binary` is a file git would not count lines of: it reports `-` instead of a
/// number, and a card that showed `+0 −0` for it would be claiming the file is
/// empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    /// The path, repo-relative, as git printed it.
    pub path: String,
    /// Lines added.
    pub added: u64,
    /// Lines deleted.
    pub deleted: u64,
    /// Whether git called the file binary.
    pub binary: bool,
}

/// Whether the commits after `reviewed` up to `head` are only merges of `base`
/// that brought in nothing of the task's own.
///
/// That holds when `reviewed` is an ancestor of `head`, every commit on the
/// first-parent line from `reviewed` to `head` is a merge, and the task's diff
/// against `base` (`base...reviewed` and `base...head`) is the same patch at both
/// commits, ignoring line numbers and blob ids (which a merge of `base` shifts).
/// A review of `reviewed` then says the same thing about `head`.
///
/// # Errors
///
/// Fails when git cannot read one of the commits.
pub fn only_base_merged_since(
    repo: &Path,
    base: &str,
    reviewed: &str,
    head: &str,
) -> Result<bool, GitError> {
    let git = Git::new(repo);
    if reviewed == head {
        return Ok(true);
    }
    if git
        .run(&["merge-base", "--is-ancestor", reviewed, head])
        .is_err()
    {
        return Ok(false);
    }
    let range = format!("{reviewed}..{head}");
    let plain = git.run(&["rev-list", "--first-parent", "--no-merges", &range])?;
    if !plain.trim().is_empty() {
        return Ok(false);
    }
    let own = |rev: &str| -> Result<String, GitError> {
        let diff = git.run(&[
            "diff",
            "--no-ext-diff",
            "--no-color",
            &format!("{base}...{rev}"),
        ])?;
        Ok(normalize_patch(&diff))
    };
    Ok(own(reviewed)? == own(head)?)
}

/// A patch with its blob ids and hunk line numbers removed, so two patches of
/// the same change at different places compare equal.
fn normalize_patch(diff: &str) -> String {
    diff.lines()
        .filter(|line| !line.starts_with("index "))
        .map(|line| match line.strip_prefix("@@") {
            Some(rest) => match rest.split_once("@@") {
                Some((_, tail)) => format!("@@{tail}"),
                None => line.to_string(),
            },
            None => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The protected paths `branch` really changes against `base` that the task's
/// `declared` paths do not name (see [`shprd_core::gate::protected_undeclared`]).
///
/// The protected list is the built-ins plus `repo`'s own `high_risk_paths`
/// from `.agents/orchestration.yaml`. It is a flag for the person, never a
/// refusal.
///
/// # Errors
///
/// Fails when git cannot list what the branch changed.
pub fn protected_touches(
    repo: &Path,
    base: &str,
    branch: &str,
    declared: &[String],
) -> Result<Vec<String>, GitError> {
    let changed = task_changes(repo, base, branch)?;
    let globs = shprd_core::ask::high_risk_globs_in(repo);
    Ok(shprd_core::gate::protected_undeclared(
        &changed, declared, &globs,
    ))
}

/// [`protected_touches`] for `task`'s latest attempt, against the run's
/// integration branch: what its Accept card, its pull request and the merge
/// policy read. Best effort: a branch git cannot read flags nothing.
pub fn protected_for_task(
    repo: &Path,
    state: &shprd_core::state::RunState,
    task: &shprd_core::state::Task,
) -> Vec<String> {
    let (Some(run), Some(attempt)) = (state.run.as_ref(), task.latest_attempt()) else {
        return Vec::new();
    };
    protected_touches(repo, &run.integration_branch, &attempt.branch, &task.scope)
        .unwrap_or_default()
}

/// The protected paths `task`'s latest attempt changes, declared or not.
///
/// A declared path is not flagged as a surprise ([`protected_for_task`]), but it
/// is still the person's to accept: this is what the land step's hold reads.
/// When git cannot answer, the result is [`PROTECTED_UNKNOWN`], never empty.
pub fn protected_hold_for_task(
    repo: &Path,
    state: &shprd_core::state::RunState,
    task: &shprd_core::state::Task,
) -> Vec<String> {
    let (Some(run), Some(attempt)) = (state.run.as_ref(), task.latest_attempt()) else {
        return Vec::new();
    };
    // Fails closed: a git error (a killed call, a ref that does not resolve, a
    // worktree being recreated) must never read as "touches nothing protected".
    // The unknown mark is a non-empty answer, so every caller holds the task
    // for the person and shows why.
    protected_touches(repo, &run.integration_branch, &attempt.branch, &[])
        .unwrap_or_else(|_| vec![PROTECTED_UNKNOWN.to_string()])
}

/// What [`protected_hold_for_task`] returns when git could not say what the
/// branch changed: the task is held, and this line tells the person why.
pub const PROTECTED_UNKNOWN: &str = "(unknown: git could not list what this branch changes)";

/// The protected paths the run's integration branch changes against its base
/// branch that no task of the run declared: the one line the milestone pull
/// request carries. Best effort: a branch git cannot read flags nothing.
pub fn protected_for_run(repo: &Path, state: &shprd_core::state::RunState) -> Vec<String> {
    let Some(run) = state.run.as_ref() else {
        return Vec::new();
    };
    let declared: Vec<String> = state
        .tasks
        .values()
        .filter(|task| task.status != shprd_core::state::TaskStatus::Dropped)
        .flat_map(|task| task.scope.iter().cloned())
        .collect();
    protected_touches(repo, &run.base_branch, &run.integration_branch, &declared)
        .unwrap_or_default()
}

/// The paths that differ between `base` and `head`.
///
/// Renames are not detected, so a rename shows up as a deletion plus an
/// addition, so both the old and the new path are listed.
pub fn changed_paths(repo: &Path, base: &str, head: &str) -> Result<Vec<String>, GitError> {
    let range = format!("{base}..{head}");
    let raw = Git::new(repo).run(&["diff", "--name-only", "-z", "--no-renames", &range])?;
    Ok(split_nul(&raw))
}

/// What `branch` changed on its own, measured against the current `base`.
///
/// The one baseline for the hand-in's hard-list check and the protected-path
/// flag. The range starts at the merge base of `base` and
/// `branch` ([`crate::sync::attempt_base`]), not at the commit the task was cut
/// from, so a task that merged the latest base is not blamed for what the base
/// gained. A path whose content at `branch` is the same as at `base` (or at
/// `origin/<base>`) came from the base and is dropped too: that covers a merge
/// base that lags behind, such as a squash-merged sibling.
///
/// # Errors
///
/// Fails when git cannot find a merge base or list the diff.
pub fn task_changes(repo: &Path, base: &str, branch: &str) -> Result<Vec<String>, GitError> {
    let git = Git::new(repo);
    let merge_base = crate::sync::attempt_base(&git, base, branch, false)?;
    let paths = changed_paths(repo, &merge_base, branch)?;
    let tracking = format!("refs/remotes/{}", crate::sync::remote_ref(base));
    let has_tracking = git
        .run(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{tracking}^{{commit}}"),
        ])
        .is_ok();
    Ok(paths
        .into_iter()
        .filter(|path| {
            let mine = blob(&git, branch, path);
            let same = |rev: &str| blob(&git, rev, path) == mine;
            !(same(base) || (has_tracking && same(&tracking)))
        })
        .collect())
}

/// The blob id of `path` at `rev`, [`None`] when it is not there.
fn blob(git: &Git, rev: &str, path: &str) -> Option<String> {
    git.run(&["rev-parse", "--verify", "--quiet", &format!("{rev}:{path}")])
        .ok()
        .map(|out| out.trim().to_string())
}

/// The files that differ between `base` and `head`, with their line counts.
///
/// It is what the accept card's Changes section reads: the same range
/// [`changed_paths`] walks, asked for counts instead of names. `--no-renames`
/// for the same reason: a rename is a deletion and an addition, which is what
/// the count is about.
pub fn file_stats(repo: &Path, base: &str, head: &str) -> Result<Vec<FileStat>, GitError> {
    let range = format!("{base}..{head}");
    let raw = Git::new(repo).run(&["diff", "--numstat", "-z", "--no-renames", &range])?;
    Ok(parse_numstat(&raw))
}

/// Parses `git diff --numstat -z` output.
///
/// Each record is `added<TAB>deleted<TAB>path` ended by a NUL; a binary file
/// has `-` where the numbers go. A record that is not three fields is dropped
/// rather than guessed at: the count is a display detail, and a half-read one
/// would be a wrong number in front of a person.
fn parse_numstat(text: &str) -> Vec<FileStat> {
    text.split('\0')
        .filter(|record| !record.is_empty())
        .filter_map(|record| {
            let mut fields = record.splitn(3, '\t');
            let added = fields.next()?;
            let deleted = fields.next()?;
            let path = fields.next()?;
            let binary = added == "-" || deleted == "-";
            Some(FileStat {
                path: path.to_string(),
                added: added.parse().unwrap_or(0),
                deleted: deleted.parse().unwrap_or(0),
                binary,
            })
        })
        .collect()
}

/// Splits NUL-separated git output into fields, dropping the empty tail.
fn split_nul(text: &str) -> Vec<String> {
    text.split('\0')
        .filter(|field| !field.is_empty())
        .map(|field| field.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn numstat_records_become_file_stats() {
        let raw = "12\t3\tcrates/shprd-git/src/git.rs\0-\t-\tassets/logo.png\0";
        assert_eq!(
            parse_numstat(raw),
            vec![
                FileStat {
                    path: "crates/shprd-git/src/git.rs".to_string(),
                    added: 12,
                    deleted: 3,
                    binary: false,
                },
                FileStat {
                    path: "assets/logo.png".to_string(),
                    added: 0,
                    deleted: 0,
                    binary: true,
                },
            ]
        );
    }

    #[test]
    fn a_record_that_is_not_three_fields_is_dropped() {
        assert!(parse_numstat("").is_empty());
        assert!(parse_numstat("12\t3\0").is_empty());
        // A path with a tab in it keeps the tab: only the first two are split off.
        let odd = parse_numstat("1\t2\ta\tb\0");
        assert_eq!(odd.len(), 1);
        assert_eq!(odd[0].path, "a\tb");
    }

    #[test]
    fn nul_separated_output_splits_into_paths() {
        assert_eq!(split_nul("a\0b/c\0"), strings(&["a", "b/c"]));
        assert!(split_nul("").is_empty());
    }
}

/// Whether `path` looks like something that holds a secret.
///
/// A whole-folder commit — the first commit of a folder a person just added to
/// the window, or the checkpoint a hand-off makes — would otherwise commit a
/// key file or a cloud credential, which is the one mistake a person cannot undo
/// by editing a file. `.env` files are on this list through
/// [`shprd_core::scope::forbidden`]; this adds the files a credential usually
/// lives in. Only the name is read: what a file holds is not.
pub fn looks_secret(path: &str) -> bool {
    if shprd_core::scope::forbidden(path).is_some() {
        return true;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    let named = matches!(
        lower.as_str(),
        "id_rsa"
            | "id_dsa"
            | "id_ecdsa"
            | "id_ed25519"
            | ".netrc"
            | ".pgpass"
            | ".npmrc"
            | ".pypirc"
            | "credentials"
            | "credentials.json"
            | "secrets.json"
            | "secrets.toml"
            | "auth.json"
            | "service-account.json"
    );
    named
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with(".keystore")
        || lower.ends_with(".jks")
        || lower.contains("service-account")
        || lower.contains("service_account")
}

#[cfg(test)]
mod secret_tests {
    use super::*;

    #[test]
    fn a_credential_by_name_is_a_secret_and_an_ordinary_file_is_not() {
        for path in [
            ".env",
            ".env.local",
            "deploy/id_ed25519",
            "certs/server.pem",
            "deploy/service-account.json",
            ".netrc",
            ".shprd/briefs/r1/T1.md",
        ] {
            assert!(looks_secret(path), "{path}");
        }
        for path in [
            "README.md",
            "src/main.rs",
            ".env.example",
            "key.rs",
            "certs/README.md",
            "Cargo.toml",
        ] {
            assert!(!looks_secret(path), "{path}");
        }
    }
}
