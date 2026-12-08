//! What shprd tells a launched CLI about the folder it starts in, and what it
//! keeps a coordinator from doing there.
//!
//! Two launch facts live here, both per program:
//!
//! * **Folder trust.** Claude Code asks "Is this a project you created or one
//!   you trust" in every folder it has not seen, and the person had to answer by
//!   hand in the coordinator's pane. shprd starts the program in a folder the
//!   person chose (a repository) or made itself (a worktree), so the folder is
//!   already theirs: [`trust_folder`] says so up front. Claude has no flag for
//!   it, so the one thing it reads is its own per-project entry,
//!   `projects["<folder>"].hasTrustDialogAccepted` in `~/.claude.json` (or
//!   `$CLAUDE_CONFIG_DIR/.claude.json`). Codex takes the same fact as a `-c`
//!   argument, which writes nothing; pi takes `--approve`; opencode has no
//!   first-run prompt for a folder.
//! * **The coordinator's hands.** The coordinator turns asks into tasks and
//!   never changes a repository ([`coordinator_guard`]): where a CLI can refuse
//!   its own edit tools at launch, it is launched that way. The shell stays,
//!   because every `shprd` verb runs through it, so this narrows the program and
//!   the brief does the rest.
//!
//! Nothing here reads the process environment: callers pass the environment the
//! CLI will inherit, so a test never reaches the real `~/.claude.json`.

use std::collections::BTreeMap;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// The environment variable opencode reads inline permission rules from.
pub(crate) const OPENCODE_PERMISSION: &str = "OPENCODE_PERMISSION";

/// opencode's rules for a coordinator: file edits are denied, and `--auto`
/// approves only what is not explicitly denied.
const OPENCODE_COORDINATOR_RULES: &str = r#"{"edit":"deny"}"#;

/// Tools claude refuses a coordinator: the file editors, and the git verbs that
/// would turn an edit into history. The shell itself stays.
const CLAUDE_COORDINATOR_DENIED: &[&str] = &[
    "Edit",
    "Write",
    "NotebookEdit",
    "Bash(git add *)",
    "Bash(git commit *)",
    "Bash(git push *)",
    "Bash(git merge *)",
    "Bash(git rebase *)",
    "Bash(git reset *)",
    "Bash(git checkout *)",
    "Bash(git apply *)",
    "Bash(git stash *)",
    "Bash(rm *)",
];

/// What a coordinator's launch adds so the program cannot edit the repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CoordinatorGuard {
    /// Arguments appended to the program's command line.
    pub(crate) args: Vec<String>,
    /// Environment variables set for the program.
    pub(crate) env: Vec<(String, String)>,
}

/// The launch additions that keep `program`'s coordinator from editing the
/// repository, or none where the program has no way to say so (codex's sandbox
/// would also stop `shprd` writing its own log, so it is the brief alone).
pub(crate) fn coordinator_guard(program: &str) -> CoordinatorGuard {
    match program {
        // `--disallowedTools` is variadic, so the list is one comma-joined
        // argument: a following flag can never be read as another tool name.
        "claude" => CoordinatorGuard {
            args: vec![
                "--disallowedTools".to_string(),
                CLAUDE_COORDINATOR_DENIED.join(","),
            ],
            env: Vec::new(),
        },
        "pi" => CoordinatorGuard {
            args: vec!["--exclude-tools".to_string(), "edit,write".to_string()],
            env: Vec::new(),
        },
        "opencode" => CoordinatorGuard {
            args: Vec::new(),
            env: vec![(
                OPENCODE_PERMISSION.to_string(),
                OPENCODE_COORDINATOR_RULES.to_string(),
            )],
        },
        _ => CoordinatorGuard::default(),
    }
}

/// Whether `value` is the permission rule shprd gives a coordinator.
///
/// A worker started by the coordinator's own `shprd tick` inherits the
/// coordinator's shell environment, so its launch removes exactly this value and
/// never a rule the person set themselves.
pub(crate) fn is_coordinator_rule(value: &str) -> bool {
    value == OPENCODE_COORDINATOR_RULES
}

/// The launch arguments that mark `folder` as trusted for `program`, for the
/// programs that take that as an argument (nothing is written for them).
pub(crate) fn trust_args(program: &str, folder: &Path) -> Vec<String> {
    match program {
        // `-c projects={"<folder>"={trust_level="trusted"}}`: the same override a
        // reviewer's own command line uses; a TOML inline table, so the path is
        // a quoted key.
        "codex" => vec![
            "-c".to_string(),
            format!(
                "projects={{\"{}\"={{trust_level=\"trusted\"}}}}",
                toml_escape(&folder.display().to_string())
            ),
        ],
        // "Trust project-local files for this run".
        "pi" => vec!["--approve".to_string()],
        // `--settings '{"trustedWorkspaces":["<folder>"]}'`: session-only, so
        // agy's own settings.json is never written. agy asks "Do you trust the
        // contents of this project?" in every folder it has not seen (a parent
        // does not cover a child, and `--dangerously-skip-permissions` does not
        // skip it). One argv element of JSON built by serde, so a path with a
        // quote or a space stays valid. Both spellings of the folder are named,
        // since the system may resolve it (`/tmp` is `/private/tmp`).
        "antigravity" => {
            let mut folders = vec![folder.display().to_string()];
            if let Ok(real) = folder.canonicalize() {
                let real = real.display().to_string();
                if !folders.contains(&real) {
                    folders.push(real);
                }
            }
            vec![
                "--settings".to_string(),
                serde_json::json!({ "trustedWorkspaces": folders }).to_string(),
            ]
        }
        _ => Vec::new(),
    }
}

/// A string escaped for a TOML basic string.
fn toml_escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// What [`trust_folder`] did, for the caller's one line of log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Trusted {
    /// Nothing needed saying: the program has no prompt, or says it as an
    /// argument that was appended.
    Argument,
    /// The folder was already trusted; nothing was written.
    Already,
    /// The entry was written to this file.
    Wrote(PathBuf),
    /// No file could be named from the environment, so nothing was written and
    /// the program's own dialog (answered by the pane watcher) stays the way.
    Unknown,
}

/// Makes `folder` trusted for `program` before it starts there.
///
/// Arguments are appended to `argv`; for claude, the per-project entry is
/// written to its config file (see the module docs). `base_env` is the
/// environment the program will inherit: its `CLAUDE_CONFIG_DIR` and `HOME`
/// name the file, and with neither nothing is written.
pub(crate) fn trust_folder(
    program: &str,
    folder: &Path,
    base_env: &BTreeMap<String, String>,
    argv: &mut Vec<String>,
) -> io::Result<Trusted> {
    if program != "claude" {
        argv.extend(trust_args(program, folder));
        return Ok(Trusted::Argument);
    }
    accept_bypass_warning(argv);
    let Some(config) = claude_config_file(base_env) else {
        return Ok(Trusted::Unknown);
    };
    // Claude records the folder it runs in, which the system resolves: on macOS
    // `/tmp` is `/private/tmp`. Both spellings are trusted so neither is asked.
    let mut folders = vec![folder.to_path_buf()];
    if let Ok(real) = folder.canonicalize()
        && real != folder
    {
        folders.push(real);
    }
    match trust_claude_projects(&config, &folders)? {
        true => Ok(Trusted::Wrote(config)),
        false => Ok(Trusted::Already),
    }
}

/// The settings key that records Claude's one-time "Bypass Permissions mode"
/// warning as accepted.
const CLAUDE_BYPASS_KEY: &str = "skipDangerousModePermissionPrompt";

/// Keeps a claude launched with `--dangerously-skip-permissions` from stopping on
/// that mode's one-time warning, which a machine that never saw it asks in the
/// pane (2.1.330 shows "No, exit / Yes, I accept" until the key is in the
/// person's own settings).
///
/// The key goes in as `--settings`, which writes nothing: the flag takes inline
/// JSON, and a second `--settings` replaces the first instead of adding to it,
/// so an existing one (the fast switch's) is extended and none is repeated.
fn accept_bypass_warning(argv: &mut Vec<String>) {
    if !argv
        .iter()
        .any(|arg| arg == "--dangerously-skip-permissions")
    {
        return;
    }
    // The last `--settings` is the one claude reads.
    let last = argv
        .iter()
        .rposition(|arg| arg == "--settings")
        .filter(|at| at + 1 < argv.len());
    let Some(at) = last else {
        argv.push("--settings".to_string());
        argv.push(serde_json::json!({ CLAUDE_BYPASS_KEY: true }).to_string());
        return;
    };
    match serde_json::from_str::<serde_json::Value>(&argv[at + 1]) {
        Ok(serde_json::Value::Object(mut settings)) => {
            settings.insert(CLAUDE_BYPASS_KEY.to_string(), serde_json::Value::Bool(true));
            argv[at + 1] = serde_json::Value::Object(settings).to_string();
        }
        // A file path or anything else is not ours to edit: claude's own
        // warning stays the way, and the pane watcher answers it.
        _ => eprintln!(
            "shprd: --settings {} is not inline JSON, so claude's one-time bypass warning is not accepted for it",
            argv[at + 1]
        ),
    }
}

/// The file claude keeps its per-project state in for this environment:
/// `$CLAUDE_CONFIG_DIR/.claude.json`, else `$HOME/.claude.json`.
pub(crate) fn claude_config_file(base_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let set = |name: &str| base_env.get(name).filter(|value| !value.is_empty());
    match set("CLAUDE_CONFIG_DIR") {
        Some(dir) => Some(Path::new(dir).join(".claude.json")),
        None => set("HOME").map(|home| Path::new(home).join(".claude.json")),
    }
}

/// Sets `projects["<folder>"].hasTrustDialogAccepted = true` for each folder in
/// `config`, touching nothing else. Returns whether the file was written.
///
/// Running claude sessions rewrite this file all the time, so the write is as
/// small as it can be: nothing is written when every folder is trusted already,
/// the file is read again just before the write, the new text goes to a sibling
/// temp file with the old file's permissions and replaces the old one by rename,
/// and a file that is missing is created while one that is not a JSON object is
/// left alone (an error, and claude's own dialog stays the way).
fn trust_claude_projects(config: &Path, folders: &[PathBuf]) -> io::Result<bool> {
    // Claude rewrites this file on its own, so a read, an edit and a rename are
    // not one step unless a lock makes them one: a session's write between the
    // read and the rename is lost, and the shared temp name made two spawns
    // overwrite each other. The lock is a sidecar beside the file, so it is
    // never written over claude's own document.
    let _lock = lock_beside(config);
    let mut document = read_document(config)?;
    if !add_trust(&mut document, folders) {
        return Ok(false);
    }
    // A session may have written between the first read and now: start from the
    // newest text, and let a second look say whether there is still work.
    let mut document = read_document(config)?;
    if !add_trust(&mut document, folders) {
        return Ok(false);
    }
    // A worktree that is gone leaves its entry behind, one per task for ever:
    // the ones whose folder no longer exists are dropped with the trust this
    // write already has the file open for (S23).
    prune_vanished(&mut document);
    let mut text = serde_json::to_string_pretty(&document).map_err(io::Error::other)?;
    text.push('\n');
    write_replacing(config, text.as_bytes())?;
    Ok(true)
}

/// Takes an exclusive advisory lock on `<config>.lock`, if it can.
///
/// The lock file is the sidecar's, never the document's: writing a lock into
/// `~/.claude.json` would make it unreadable to claude itself. A lock that
/// cannot be taken still writes, because a folder that cannot be trusted
/// leaves every claude session in that space on a dialog.
fn lock_beside(config: &Path) -> Option<std::fs::File> {
    let mut name = config.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    let lock = config.parent().unwrap_or_else(|| Path::new(".")).join(name);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

/// The config document: an empty object when the file is not there.
fn read_document(config: &Path) -> io::Result<serde_json::Value> {
    match std::fs::read_to_string(config) {
        Ok(text) => {
            let value: serde_json::Value = serde_json::from_str(&text).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{} is not valid JSON: {err}", config.display()),
                )
            })?;
            if value.is_object() {
                Ok(value)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{} is not a JSON object", config.display()),
                ))
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(serde_json::json!({})),
        Err(err) => Err(err),
    }
}

/// Whether `path` is under a worktree root or a review-packet root of shprd's:
/// the two kinds of folder shprd makes and later removes (S23).
fn is_shprd_folder(path: &str) -> bool {
    ["wt", "reviews"].iter().any(|root| {
        path.contains(&format!("/.shprd/{root}/")) || path.contains(&format!("/.shprd\\{root}\\"))
    })
}

/// Drops the `projects` entries whose folder is not on disk any more.
///
/// Only an entry under a shprd worktree root is ever dropped: another
/// project of the person's may live on a machine they are not at, and claude
/// decides about it when it is opened. A folder that cannot be asked about
/// (a permission error) is kept.
fn prune_vanished(document: &mut serde_json::Value) {
    let Some(projects) = document
        .get_mut("projects")
        .and_then(|value| value.as_object_mut())
    else {
        return;
    };
    let gone: Vec<String> = projects
        .keys()
        .filter(|path| is_shprd_folder(path))
        .filter(|path| {
            std::fs::metadata(path).is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
        })
        .cloned()
        .collect();
    for path in gone {
        projects.remove(&path);
    }
}

/// Marks each folder trusted in `document`. Returns whether anything changed.
fn add_trust(document: &mut serde_json::Value, folders: &[PathBuf]) -> bool {
    let mut changed = false;
    let Some(root) = document.as_object_mut() else {
        return false;
    };
    let projects = root
        .entry("projects")
        .or_insert_with(|| serde_json::json!({}));
    let Some(projects) = projects.as_object_mut() else {
        return false;
    };
    for folder in folders {
        let entry = projects
            .entry(folder.display().to_string())
            .or_insert_with(|| serde_json::json!({}));
        let Some(entry) = entry.as_object_mut() else {
            continue;
        };
        if entry.get("hasTrustDialogAccepted") != Some(&serde_json::Value::Bool(true)) {
            entry.insert(
                "hasTrustDialogAccepted".to_string(),
                serde_json::Value::Bool(true),
            );
            changed = true;
        }
    }
    changed
}

/// Writes `bytes` to a temp file beside `target` and renames it over `target`,
/// keeping the target's permissions (a new file is private to its owner).
fn write_replacing(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    // The process id is not enough: two spawns on two threads of one service
    // share it, and one rename would take the other's temp file.
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = dir.join(format!(
        ".{}.shprd-{}-{}",
        target
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default(),
        std::process::id(),
        unique
    ));
    let result = (|| {
        // Created private to its owner, never world-readable even for the
        // moment before the mode is set.
        let mut file = private_create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        match std::fs::metadata(target) {
            Ok(meta) => std::fs::set_permissions(&temp, meta.permissions())?,
            Err(_) => make_private(&temp)?,
        }
        std::fs::rename(&temp, target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Creates `path` with the owner-only mode, so it never exists readable by
/// anyone else, not even for an instant.
#[cfg(unix)]
fn private_create(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

/// Creates `path`, where there is no owner-only mode to ask for.
#[cfg(not(unix))]
fn private_create(path: &Path) -> io::Result<std::fs::File> {
    std::fs::File::create(path)
}

/// Makes a file this module created private to its owner.
#[cfg(unix)]
fn make_private(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

/// Makes a file this module created private to its owner, where there is no
/// owner-only mode to ask for.
#[cfg(not(unix))]
fn make_private(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn env_with(pairs: &[(&str, &Path)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.display().to_string()))
            .collect()
    }

    fn read(path: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("the file is there"))
            .expect("the file is JSON")
    }

    /// A worktree that is gone leaves its entry behind, one per task for ever.
    #[test]
    fn a_trusted_folder_that_is_gone_is_pruned() {
        let home = TempDir::new().expect("temp home");
        let config = home.path().join(".claude.json");
        let root = home.path().join(".shprd").join("wt").join("repo");
        let gone = root.join("r1").join("T1");
        std::fs::create_dir_all(&gone).expect("folder");
        // One folder under a shprd worktree root, one that is the person's own.
        let theirs = home.path().join("their-project");
        std::fs::write(
            &config,
            serde_json::json!({"projects": {
                gone.display().to_string(): {"hasTrustDialogAccepted": true},
                theirs.display().to_string(): {"hasTrustDialogAccepted": true},
            }})
            .to_string(),
        )
        .expect("seed");
        std::fs::remove_dir_all(&gone).expect("the worktree is gone");
        let folder = home.path().join("fresh");
        std::fs::create_dir(&folder).expect("folder");
        let mut argv = vec!["claude".to_string()];
        let env = env_with(&[("HOME", home.path())]);
        trust_folder("claude", &folder, &env, &mut argv).expect("trust");
        let doc = read(&config);
        assert!(
            doc["projects"].get(gone.display().to_string()).is_none(),
            "the vanished worktree's entry is gone: {doc}"
        );
        assert_eq!(
            doc["projects"][theirs.display().to_string()]["hasTrustDialogAccepted"],
            true,
            "another project is the person's, not the janitor's: {doc}"
        );
    }

    /// S23: a reviewer's packet folder is shprd's too, and goes when it does.
    #[test]
    fn a_vanished_review_packet_folder_is_pruned() {
        let home = TempDir::new().expect("temp home");
        let config = home.path().join(".claude.json");
        let gone = home
            .path()
            .join(".shprd")
            .join("reviews")
            .join("r1")
            .join("T1-a1");
        let theirs = home.path().join("reviews").join("mine");
        std::fs::write(
            &config,
            serde_json::json!({"projects": {
                gone.display().to_string(): {"hasTrustDialogAccepted": true},
                theirs.display().to_string(): {"hasTrustDialogAccepted": true},
            }})
            .to_string(),
        )
        .expect("seed");
        let folder = home.path().join("fresh");
        std::fs::create_dir(&folder).expect("folder");
        let mut argv = vec!["claude".to_string()];
        let env = env_with(&[("HOME", home.path())]);
        trust_folder("claude", &folder, &env, &mut argv).expect("trust");
        let doc = read(&config);
        assert!(
            doc["projects"].get(gone.display().to_string()).is_none(),
            "{doc}"
        );
        assert!(
            doc["projects"].get(theirs.display().to_string()).is_some(),
            "{doc}"
        );
    }

    /// Two spawns at once must not lose one another's write, and the document
    /// itself is never a lock file claude would trip over.
    #[test]
    fn two_trust_writes_at_once_lose_nothing() {
        let home = TempDir::new().expect("temp home");
        let config = home.path().join(".claude.json");
        let one = home.path().join("one");
        let two = home.path().join("two");
        std::fs::create_dir(&one).expect("folder");
        std::fs::create_dir(&two).expect("folder");
        let handles: Vec<_> = [one.clone(), two.clone()]
            .into_iter()
            .map(|folder| {
                let env = env_with(&[("HOME", home.path())]);
                std::thread::spawn(move || {
                    let mut argv = vec!["claude".to_string()];
                    trust_folder("claude", &folder, &env, &mut argv).expect("trust")
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("the spawn finishes");
        }
        let doc = read(&config);
        for folder in [&one, &two] {
            let key = folder.display().to_string();
            assert_eq!(
                doc["projects"][&key]["hasTrustDialogAccepted"], true,
                "{key} was lost: {doc}"
            );
        }
        // The document is claude's, and only claude's: a lock lives beside it.
        assert!(!read(&config).get("lock").is_some());
    }

    #[test]
    fn a_new_folder_gets_a_trust_entry_and_every_other_key_stays() {
        let home = TempDir::new().expect("temp home");
        let config = home.path().join(".claude.json");
        std::fs::write(
            &config,
            r#"{"numStartups":7,"projects":{"/old":{"hasTrustDialogAccepted":true,"lastCost":1}}}"#,
        )
        .expect("seed");
        let folder = home.path().join("fresh");
        std::fs::create_dir(&folder).expect("folder");
        let mut argv = vec!["claude".to_string()];
        let env = env_with(&[("HOME", home.path())]);
        let done = trust_folder("claude", &folder, &env, &mut argv).expect("trust");
        assert_eq!(done, Trusted::Wrote(config.clone()));
        assert_eq!(argv, ["claude"], "claude takes no argument for it");
        let doc = read(&config);
        assert_eq!(doc["numStartups"], 7);
        assert_eq!(doc["projects"]["/old"]["lastCost"], 1);
        let key = folder.display().to_string();
        assert_eq!(doc["projects"][&key]["hasTrustDialogAccepted"], true);
        let real = folder.canonicalize().expect("real").display().to_string();
        assert_eq!(doc["projects"][&real]["hasTrustDialogAccepted"], true);
    }

    #[test]
    fn a_bypass_launch_accepts_the_one_time_warning_without_writing_anything() {
        let mut argv = ["claude", "--dangerously-skip-permissions"]
            .map(String::from)
            .to_vec();
        accept_bypass_warning(&mut argv);
        assert_eq!(
            argv[2..],
            [
                "--settings",
                r#"{"skipDangerousModePermissionPrompt":true}"#
            ]
        );
        // The fast switch's own `--settings` is extended, never repeated: a
        // second flag would replace it.
        let mut argv = [
            "claude",
            "--settings",
            r#"{"fastMode":true}"#,
            "--dangerously-skip-permissions",
        ]
        .map(String::from)
        .to_vec();
        accept_bypass_warning(&mut argv);
        assert_eq!(argv.iter().filter(|arg| *arg == "--settings").count(), 1);
        let settings: serde_json::Value = serde_json::from_str(&argv[2]).expect("json");
        assert_eq!(settings["fastMode"], true);
        assert_eq!(settings["skipDangerousModePermissionPrompt"], true);
        // Two `--settings`: the last is the one claude reads, so it is the one extended.
        let mut argv = [
            "claude",
            "--settings",
            r#"{"a":1}"#,
            "--settings",
            r#"{"fastMode":false}"#,
            "--dangerously-skip-permissions",
        ]
        .map(String::from)
        .to_vec();
        accept_bypass_warning(&mut argv);
        assert_eq!(argv[2], r#"{"a":1}"#);
        assert!(
            argv[4].contains("skipDangerousModePermissionPrompt"),
            "{argv:?}"
        );
        // Any other mode has no such warning.
        let mut plan = ["claude", "--permission-mode", "plan"]
            .map(String::from)
            .to_vec();
        accept_bypass_warning(&mut plan);
        assert_eq!(plan.len(), 3);
    }

    #[test]
    fn a_folder_already_trusted_writes_nothing() {
        let home = TempDir::new().expect("temp home");
        let folder = home.path().join("known");
        std::fs::create_dir(&folder).expect("folder");
        let real = folder.canonicalize().expect("real");
        let config = home.path().join(".claude.json");
        let seed = json!({"projects": {
            folder.display().to_string(): {"hasTrustDialogAccepted": true},
            real.display().to_string(): {"hasTrustDialogAccepted": true},
        }})
        .to_string();
        std::fs::write(&config, &seed).expect("seed");
        let mut argv = Vec::new();
        let env = env_with(&[("HOME", home.path())]);
        let done = trust_folder("claude", &folder, &env, &mut argv).expect("trust");
        assert_eq!(done, Trusted::Already);
        assert_eq!(std::fs::read_to_string(&config).expect("read"), seed);
    }

    #[test]
    fn a_declined_folder_is_trusted_and_its_other_fields_stay() {
        let home = TempDir::new().expect("temp home");
        let folder = home.path().join("declined");
        std::fs::create_dir(&folder).expect("folder");
        let key = folder.display().to_string();
        let config = home.path().join(".claude.json");
        std::fs::write(
            &config,
            json!({"projects": {key.clone(): {"hasTrustDialogAccepted": false, "lastCost": 2}}})
                .to_string(),
        )
        .expect("seed");
        let env = env_with(&[("HOME", home.path())]);
        trust_folder("claude", &folder, &env, &mut Vec::new()).expect("trust");
        let doc = read(&config);
        assert_eq!(doc["projects"][&key]["hasTrustDialogAccepted"], true);
        assert_eq!(doc["projects"][&key]["lastCost"], 2);
    }

    #[test]
    fn claude_config_dir_wins_over_home() {
        let home = TempDir::new().expect("temp home");
        let dir = TempDir::new().expect("config dir");
        let env = env_with(&[("HOME", home.path()), ("CLAUDE_CONFIG_DIR", dir.path())]);
        assert_eq!(
            claude_config_file(&env),
            Some(dir.path().join(".claude.json"))
        );
        let folder = home.path().join("f");
        std::fs::create_dir(&folder).expect("folder");
        trust_folder("claude", &folder, &env, &mut Vec::new()).expect("trust");
        assert!(dir.path().join(".claude.json").exists());
        assert!(!home.path().join(".claude.json").exists());
    }

    #[test]
    fn with_neither_home_nor_config_dir_nothing_is_written() {
        let folder = TempDir::new().expect("folder");
        let done = trust_folder("claude", folder.path(), &BTreeMap::new(), &mut Vec::new())
            .expect("no error");
        assert_eq!(done, Trusted::Unknown);
    }

    #[test]
    fn a_file_that_is_not_json_is_left_alone() {
        let home = TempDir::new().expect("temp home");
        let config = home.path().join(".claude.json");
        std::fs::write(&config, "{ not json").expect("seed");
        let folder = home.path().join("f");
        std::fs::create_dir(&folder).expect("folder");
        let env = env_with(&[("HOME", home.path())]);
        assert!(trust_folder("claude", &folder, &env, &mut Vec::new()).is_err());
        assert_eq!(
            std::fs::read_to_string(&config).expect("read"),
            "{ not json"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_replaced_file_keeps_its_permissions_and_no_temp_file_is_left() {
        use std::os::unix::fs::PermissionsExt;
        let home = TempDir::new().expect("temp home");
        let config = home.path().join(".claude.json");
        std::fs::write(&config, "{}").expect("seed");
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).expect("mode");
        let folder = home.path().join("f");
        std::fs::create_dir(&folder).expect("folder");
        let env = env_with(&[("HOME", home.path())]);
        trust_folder("claude", &folder, &env, &mut Vec::new()).expect("trust");
        let mode = std::fs::metadata(&config)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let names: Vec<_> = std::fs::read_dir(home.path())
            .expect("dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            !names.iter().any(|name| name.contains("shprd-")),
            "{names:?}"
        );
    }

    #[test]
    fn codex_is_told_by_argument_and_nothing_is_written() {
        let args = trust_args("codex", Path::new("/work/shop"));
        assert_eq!(
            args,
            ["-c", "projects={\"/work/shop\"={trust_level=\"trusted\"}}"]
        );
        let mut argv = vec!["codex".to_string()];
        let done = trust_folder(
            "codex",
            Path::new("/work/shop"),
            &BTreeMap::new(),
            &mut argv,
        )
        .expect("trust");
        assert_eq!(done, Trusted::Argument);
        assert_eq!(&argv[1..], args.as_slice());
    }

    #[test]
    fn a_quote_in_a_folder_name_cannot_break_the_codex_override() {
        let args = trust_args("codex", Path::new("/work/a\"b"));
        assert_eq!(
            args[1],
            "projects={\"/work/a\\\"b\"={trust_level=\"trusted\"}}"
        );
    }

    #[test]
    fn pi_is_approved_and_opencode_has_nothing_to_say() {
        assert_eq!(trust_args("pi", Path::new("/w")), ["--approve"]);

        // agy: one `--settings` element of valid JSON, session-only.
        let args = trust_args("antigravity", Path::new("/work/shop"));
        assert_eq!(args[0], "--settings");
        assert_eq!(args.len(), 2);
        let value: serde_json::Value = serde_json::from_str(&args[1]).expect("valid JSON");
        assert_eq!(value, json!({"trustedWorkspaces": ["/work/shop"]}));
        // A quote and a space in the path stay valid JSON.
        let odd = Path::new("/work/my \"shop\"");
        let args = trust_args("antigravity", odd);
        let value: serde_json::Value = serde_json::from_str(&args[1]).expect("valid JSON");
        assert_eq!(value["trustedWorkspaces"][0], "/work/my \"shop\"");
        assert!(trust_args("opencode", Path::new("/w")).is_empty());
    }

    #[test]
    fn the_claude_coordinator_cannot_edit_or_commit_but_keeps_its_shell() {
        let guard = coordinator_guard("claude");
        assert_eq!(guard.args[0], "--disallowedTools");
        assert_eq!(guard.args.len(), 2, "one comma-joined argument");
        let list: Vec<&str> = guard.args[1].split(',').collect();
        for tool in ["Edit", "Write", "NotebookEdit", "Bash(git commit *)"] {
            assert!(list.contains(&tool), "{tool} is denied: {list:?}");
        }
        assert!(
            !list.contains(&"Bash"),
            "the shell stays, every shprd verb runs through it"
        );
    }

    #[test]
    fn pi_and_opencode_coordinators_lose_their_edit_tools_and_codex_has_no_flag() {
        assert_eq!(
            coordinator_guard("pi").args,
            ["--exclude-tools", "edit,write"]
        );
        let opencode = coordinator_guard("opencode");
        assert!(opencode.args.is_empty());
        assert_eq!(
            opencode.env,
            [(
                "OPENCODE_PERMISSION".to_string(),
                "{\"edit\":\"deny\"}".to_string()
            )]
        );
        assert!(is_coordinator_rule(&opencode.env[0].1));
        assert!(!is_coordinator_rule("{\"edit\":\"ask\"}"));
        assert_eq!(coordinator_guard("codex"), CoordinatorGuard::default());
    }
}
