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
    only_merges_of(repo, Some(base), reviewed, head)
}

/// Like [`only_base_merged_since`] with no base name: the task's diff is
/// judged against the commits the merges themselves brought in, so it reads
/// nothing from the network and does not depend on where a branch points now.
///
/// # Errors
///
/// Fails when git cannot read one of the commits.
pub fn only_merges_since(repo: &Path, reviewed: &str, head: &str) -> Result<bool, GitError> {
    only_merges_of(repo, None, reviewed, head)
}

fn only_merges_of(
    repo: &Path,
    base: Option<&str>,
    reviewed: &str,
    head: &str,
) -> Result<bool, GitError> {
    only_merges_except(repo, base, reviewed, head, &[])
}

/// Like [`only_base_merged_since`], leaving the paths matching `except` (git
/// globs) out of the task's diff: files the engine rebuilt itself are not the
/// task's own lines.
///
/// # Errors
///
/// Fails when git cannot read one of the commits.
pub fn only_base_merged_since_except(
    repo: &Path,
    base: &str,
    reviewed: &str,
    head: &str,
    except: &[String],
) -> Result<bool, GitError> {
    only_merges_except(repo, Some(base), reviewed, head, except)
}

fn only_merges_except(
    repo: &Path,
    base: Option<&str>,
    reviewed: &str,
    head: &str,
    except: &[String],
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
    // The base as it is now, then each commit the merges brought in: a base
    // that moved again since the merge (or a name that no longer points where
    // it did) must not make a clean merge look like a change.
    let merges = git.run(&[
        "rev-list",
        "--first-parent",
        "--merges",
        "--parents",
        &range,
    ])?;
    let merged: Vec<String> = merges
        .lines()
        .flat_map(|line| line.split_whitespace().skip(2).map(str::to_string))
        .collect();
    for base in base.map(str::to_string).iter().chain(&merged) {
        if own_patch(&git, base, reviewed, except)? == own_patch(&git, base, head, except)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The task's diff against `base` at `rev`, comparable across merges.
fn own_patch(git: &Git, base: &str, rev: &str, except: &[String]) -> Result<String, GitError> {
    let range = format!("{base}...{rev}");
    let mut args = vec!["diff", "--no-ext-diff", "--no-color", range.as_str()];
    let excluded: Vec<String> = except
        .iter()
        .map(|glob| format!(":(exclude,glob){}", glob.trim().trim_start_matches("./")))
        .collect();
    if !excluded.is_empty() {
        args.extend(["--", "."]);
        args.extend(excluded.iter().map(String::as_str));
    }
    let diff = git.run(&args)?;
    Ok(normalize_patch(&diff))
}

/// What a redo of an accepted attempt changed beyond merging the base.
///
/// `accepted` is the head a person decided on and `head` is the redo's head,
/// which has the latest `base` merged in. The base it merged is the newest base
/// commit `head` contains; merging that into `accepted` is what the redo had to
/// do mechanically, so the redo's own change is `head` against that merge. A
/// file the merge could not do alone is a conflict the worker had to write a
/// resolution for, and that resolution is the worker's own change: it is kept
/// in the patch (against the merge's conflict-marked file), never left out, so
/// a person's decision is never carried over what nobody has seen. The patch is
/// empty only when the worker did nothing but a clean merge.
///
/// `None` when it cannot be told (`accepted` is not an ancestor of `head`), and
/// the redo is then reviewed whole.
///
/// # Errors
///
/// Fails when git cannot read a commit or run the trial merge, or the merge
/// outlasts the local-call bound.
pub fn beyond_conflict_resolution(
    repo: &Path,
    base: &str,
    accepted: &str,
    head: &str,
) -> Result<Option<String>, GitError> {
    let git = Git::new(repo);
    if git
        .run(&["merge-base", "--is-ancestor", accepted, head])
        .is_err()
    {
        return Ok(None);
    }
    let tip = crate::sync::freshest_base(&git, base);
    let merged_base = git.run(&["merge-base", head, &tip])?;
    let mut command = std::process::Command::new("git");
    command
        .args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            accepted,
            merged_base.trim(),
        ])
        .current_dir(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null());
    let output = shprd_core::spawn::output_timeout(&mut command, shprd_core::spawn::LOCAL_TIMEOUT)
        .map_err(|source| GitError::Spawn { source })?;
    // Exit 1 is a merge with conflicts: its stdout still names the tree.
    if !matches!(output.status.code(), Some(0 | 1)) {
        return Err(GitError::Failed {
            args: vec![String::from("merge-tree")],
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let tree = stdout.lines().next().unwrap_or_default().trim().to_string();
    if tree.is_empty() {
        return Ok(None);
    }
    let mut patch = git.run(&[
        "diff",
        "--no-ext-diff",
        "--no-color",
        &tree,
        head,
        "--",
        ".",
    ])?;
    // A conflicted file whose resolution equals the marker text would diff to
    // nothing; the files themselves still make the change non-empty. The
    // reviewer gets those files' full diff against the accepted commit, so the
    // resolution is shown, not only named.
    if output.status.code() == Some(1) && patch.trim().is_empty() {
        let files: Vec<String> = stdout
            .lines()
            .skip(1)
            .take_while(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        let mut args = vec!["diff", "--no-ext-diff", "--no-color", accepted, head, "--"];
        args.extend(files.iter().map(String::as_str));
        let full = git.run(&args)?;
        patch = format!(
            "conflicted in the merge, resolved by the worker:\n{}\n{full}",
            files.join("\n")
        );
    }
    Ok(Some(patch))
}

/// The changed lines of a patch, comparable across merges of the base.
///
/// Blob ids, hunk headers and context lines are dropped: a merge of the base
/// shifts line numbers and can change the unchanged lines around a hunk (a base
/// edit within a few lines of the task's), but never the task's own added and
/// removed lines.
fn normalize_patch(diff: &str) -> String {
    diff.lines()
        .filter(|line| {
            line.starts_with("diff --git")
                || ((line.starts_with('+') || line.starts_with('-'))
                    && !line.starts_with("+++ ")
                    && !line.starts_with("--- "))
                || line.starts_with("+++ b/")
                || line.starts_with("--- a/")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The protected paths `branch` really changes against `base` that the task's
/// `declared` paths do not name (see [`shprd_core::gate::protected_undeclared`]).
///
/// The protected list is the built-ins plus the repo's `tasks.protected_paths`
/// (read through `home`'s settings, see [`shprd_core::settings::protected_globs`]).
/// It is a flag for the person, never a refusal.
///
/// # Errors
///
/// Fails when git cannot list what the branch changed.
pub fn protected_touches(
    repo: &Path,
    home: Option<&Path>,
    base: &str,
    branch: &str,
    declared: &[String],
) -> Result<Vec<String>, GitError> {
    let changed = task_changes(repo, base, branch)?;
    let globs = shprd_core::settings::protected_globs(home, repo);
    Ok(shprd_core::gate::protected_undeclared(
        &changed, declared, &globs,
    ))
}

/// The branch a task actually lands into, and so the one its diff is counted
/// against.
///
/// The open pull request's base when `head` has one (a person or the forge may
/// have retargeted it), otherwise `run_target`, the run's landing target. A
/// forge that cannot answer is the same as no pull request. The run's recorded
/// base branch is only ever the caller's `run_target` fallback: it can be a
/// stale branch the tasks never land on.
pub fn landing_target(forge: &dyn crate::forge::Forge, head: &str, run_target: &str) -> String {
    match forge.open_base(head) {
        Ok(Some(base)) if !base.trim().is_empty() => base.trim().to_string(),
        _ => run_target.to_string(),
    }
}

/// [`protected_touches`] for `task`'s latest attempt, against the run's
/// integration branch: what its Accept card, its pull request and the merge
/// policy read. Best effort: a branch git cannot read flags nothing.
pub fn protected_for_task(
    repo: &Path,
    home: Option<&Path>,
    state: &shprd_core::state::RunState,
    task: &shprd_core::state::Task,
) -> Vec<String> {
    let (Some(run), Some(attempt)) = (state.run.as_ref(), task.latest_attempt()) else {
        return Vec::new();
    };
    protected_touches(
        repo,
        home,
        &run.integration_branch,
        &attempt.branch,
        &task.scope,
    )
    .unwrap_or_default()
}

/// The protected paths `task`'s latest attempt changes, declared or not.
///
/// A declared path is not flagged as a surprise ([`protected_for_task`]), but it
/// is still the person's to accept: this is what the land step's hold reads.
/// When git cannot answer, the result is [`PROTECTED_UNKNOWN`], never empty.
pub fn protected_hold_for_task(
    repo: &Path,
    home: Option<&Path>,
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
    protected_touches(repo, home, &run.integration_branch, &attempt.branch, &[])
        .unwrap_or_else(|_| vec![PROTECTED_UNKNOWN.to_string()])
}

/// What [`protected_hold_for_task`] returns when git could not say what the
/// branch changed: the task is held, and this line tells the person why.
pub const PROTECTED_UNKNOWN: &str = "(unknown: git could not list what this branch changes)";

/// The protected paths the run's integration branch changes against its base
/// branch: the one line the run's pull request carries for the person's single
/// review. A task that touched one landed like any other, so a declared scope
/// does not hide a path here: the person sees every protected path the run
/// changed. Best effort: a branch git cannot read flags nothing.
pub fn protected_for_run(
    repo: &Path,
    home: Option<&Path>,
    state: &shprd_core::state::RunState,
) -> Vec<String> {
    let Some(run) = state.run.as_ref() else {
        return Vec::new();
    };
    protected_touches(repo, home, &run.base_branch, &run.integration_branch, &[])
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
    let tracking = format!("refs/remotes/{}", crate::sync::remote_ref(base));
    let rev = |name: &str| {
        git.run(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{name}^{{commit}}"),
        ])
        .ok()
        .map(|out| out.trim().to_string())
    };
    let tracking_sha = rev(&tracking);
    // The answer cannot change while the branch tip, the base tip and the
    // tracking tip are all unchanged, so it is kept per that triple.
    let key = match (rev(branch), rev(base)) {
        (Some(tip), Some(base_sha)) => Some((
            repo.to_path_buf(),
            base.to_string(),
            tip,
            base_sha,
            tracking_sha.clone(),
        )),
        _ => None,
    };
    if let Some(key) = &key
        && let Ok(memo) = task_changes_memo().lock()
        && let Some(hit) = memo.get(key)
    {
        return Ok(hit.clone());
    }
    #[cfg(test)]
    MISSES.with(|misses| misses.set(misses.get() + 1));
    let merge_base = crate::sync::attempt_base(&git, base, branch, false)?;
    let paths = changed_paths(repo, &merge_base, branch)?;
    // Two tree diffs replace a blob lookup per path and per ref: a path whose
    // content at `branch` equals the base's (or the tracking ref's) is not in
    // that diff, which is the "came from the base" rule.
    let differs = |from: &str| -> Result<std::collections::HashSet<String>, GitError> {
        let raw = git.run(&["diff", "--name-only", "-z", "--no-renames", from, branch])?;
        Ok(split_nul(&raw).into_iter().collect())
    };
    let from_base = differs(base)?;
    let from_tracking = if tracking_sha.is_some() {
        Some(differs(&tracking)?)
    } else {
        None
    };
    let out: Vec<String> = paths
        .into_iter()
        .filter(|path| {
            from_base.contains(path) && from_tracking.as_ref().is_none_or(|set| set.contains(path))
        })
        .collect();
    if let Some(key) = key
        && let Ok(mut memo) = task_changes_memo().lock()
    {
        if memo.len() > 512 {
            memo.clear();
        }
        memo.insert(key, out.clone());
    }
    Ok(out)
}

#[cfg(test)]
thread_local! {
    /// How many [`task_changes`] calls on this thread ran git rather than the memo.
    static MISSES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The memo key: repo, base name, branch tip, base tip, tracking tip.
type ChangesKey = (std::path::PathBuf, String, String, String, Option<String>);

/// The per-process memo behind [`task_changes`].
fn task_changes_memo()
-> &'static std::sync::Mutex<std::collections::HashMap<ChangesKey, Vec<String>>> {
    static MEMO: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<ChangesKey, Vec<String>>>,
    > = std::sync::OnceLock::new();
    MEMO.get_or_init(Default::default)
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

/// Whether a file's own text holds a credential, whatever it is called: a PEM
/// private key block or a well-known token prefix (AWS access key id, GitHub,
/// Anthropic, OpenAI and Slack tokens). It reads the first 256 KiB of a file as
/// text, and a binary file is not judged. A match is a reason to keep the file
/// out of a commit made without asking, not a promise that nothing else leaks.
pub fn holds_secret(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(256 * 1024)];
    let Ok(text) = std::str::from_utf8(head) else {
        return false;
    };
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY-----") {
        return true;
    }
    const PREFIXES: [(&str, usize); 8] = [
        ("AKIA", 16),
        ("ghp_", 30),
        ("github_pat_", 30),
        ("sk-ant-", 20),
        ("sk-proj-", 20),
        ("xoxb-", 20),
        ("xoxp-", 20),
        ("glpat-", 18),
    ];
    PREFIXES.iter().any(|(prefix, need)| {
        text.match_indices(prefix).any(|(at, _)| {
            text[at + prefix.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .count()
                >= *need
        })
    })
}

#[cfg(test)]
mod content_tests {
    use super::holds_secret;

    #[test]
    fn a_private_key_or_a_token_in_a_file_is_a_secret_and_ordinary_text_is_not() {
        assert!(holds_secret(
            b"x\n-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----"
        ));
        assert!(holds_secret(b"aws = AKIAIOSFODNN7EXAMPLE"));
        assert!(holds_secret(
            b"token: ghp_abcdefghijklmnopqrstuvwxyz0123456789"
        ));
        assert!(!holds_secret(
            b"AKIA is a prefix, and ghp_ alone is nothing"
        ));
        assert!(!holds_secret(b"fn main() { println!(\"hello\"); }"));
        assert!(!holds_secret(&[0xff, 0xfe, 0x00]));
    }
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

#[cfg(test)]
mod memo_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::Path;
    use std::process::Command;

    use super::{MISSES, task_changes};

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    fn commit(dir: &Path, path: &str, body: &str) {
        std::fs::write(dir.join(path), body).unwrap();
        git(dir, &["add", "--", path]);
        git(dir, &["commit", "-q", "-m", path]);
    }

    fn misses() -> u64 {
        MISSES.with(std::cell::Cell::get)
    }

    #[test]
    fn a_second_call_is_answered_by_the_memo_until_a_tip_moves() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "shprd test"]);
        git(dir, &["config", "user.email", "test@example.invalid"]);
        git(dir, &["config", "commit.gpgsign", "false"]);
        commit(dir, "seed.txt", "seed\n");
        git(dir, &["checkout", "-q", "-b", "t1"]);
        commit(dir, "a.txt", "a\n");

        let start = misses();
        let first = task_changes(dir, "main", "t1").unwrap();
        assert_eq!(first, vec!["a.txt".to_string()]);
        assert_eq!(misses(), start + 1, "the first call runs git");
        assert_eq!(task_changes(dir, "main", "t1").unwrap(), first);
        assert_eq!(misses(), start + 1, "the second is the memo's");

        // The branch tip moves: the answer is worked out again.
        commit(dir, "b.txt", "b\n");
        let mut moved = task_changes(dir, "main", "t1").unwrap();
        moved.sort();
        assert_eq!(moved, vec!["a.txt".to_string(), "b.txt".to_string()]);
        assert_eq!(misses(), start + 2);

        // The base tip moves (it lands `a.txt` as is): worked out again.
        git(dir, &["checkout", "-q", "main"]);
        commit(dir, "a.txt", "a\n");
        assert_eq!(
            task_changes(dir, "main", "t1").unwrap(),
            vec!["b.txt".to_string()]
        );
        assert_eq!(misses(), start + 3);

        // A tracking ref appears: part of the key, so worked out again.
        git(dir, &["update-ref", "refs/remotes/origin/main", "main"]);
        assert_eq!(
            task_changes(dir, "main", "t1").unwrap(),
            vec!["b.txt".to_string()]
        );
        assert_eq!(misses(), start + 4);
        assert_eq!(
            task_changes(dir, "main", "t1").unwrap(),
            vec!["b.txt".to_string()]
        );
        assert_eq!(misses(), start + 4);
    }
}
