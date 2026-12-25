//! The session history agent programs keep for a folder, found and deleted.
//!
//! Every harness remembers the conversations it had in a folder: Claude Code in
//! `~/.claude/projects/<folder>`, pi in `~/.pi/agent/sessions/<folder>`, Codex in
//! rollouts of one date tree whose first line names the folder, OpenCode and
//! Kilo in database rows, Antigravity in a conversation its cache maps the folder
//! to. A task's worktree and its reviewers' folders are removed when the task
//! ends, and this history would stay behind for ever.
//!
//! Where each harness keeps it is read from its own definition (the
//! `transcript` format and location of `data/harness/<id>.toml`), never spelled
//! out here. What this module is handed is a list of folders, and it finds only
//! history that belongs to *exactly* one of them: a folder is never matched by a
//! prefix, so the folder's children, its parents and its siblings are not its
//! history. The caller is what proves a folder is shprd's own task folder; this
//! module is what proves a record belongs to that folder and no other.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::spec::{HarnessSpec, TranscriptFormat};
use crate::transcript::{
    Roots, canonicalize_existing_prefix, cwd_slug, expand_path, pattern_parts, rollout_dir, walk,
};

/// How many lines of a session file are read to learn the folder it ran in.
const HEADER_LINES: usize = 40;

/// What to delete for one found piece of history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A folder, with everything in it.
    Folder(PathBuf),
    /// One session file.
    File(PathBuf),
    /// Sessions (with their messages and parts) of a SQLite database.
    Sessions {
        /// The database.
        db: PathBuf,
        /// The session ids.
        ids: Vec<String>,
    },
    /// An Antigravity conversation: its folder and its entry in the cache that
    /// maps a working directory to its newest conversation.
    Conversation {
        /// Antigravity's own root (`~/.gemini/antigravity-cli`).
        root: PathBuf,
        /// The conversation id.
        id: String,
        /// The key the cache holds for the folder.
        key: String,
    },
}

/// One piece of history that belongs to one folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The harness that kept it, e.g. `claude`.
    pub program: String,
    /// The folder it belongs to, as it was asked for.
    pub dir: PathBuf,
    /// What deleting it removes.
    pub target: Target,
    /// Its size in bytes, as far as it is known.
    pub bytes: u64,
    /// When it was last written, when that is known.
    pub touched: Option<SystemTime>,
}

impl Found {
    /// Whether nothing has written to it for `quiet`: a session whose window
    /// closed a moment ago may still be writing its last lines, and is left for
    /// a later look. A record whose time is unknown counts as settled.
    pub fn settled(&self, quiet: Duration) -> bool {
        self.touched.is_none_or(|at| {
            SystemTime::now()
                .duration_since(at)
                .is_ok_and(|age| age >= quiet)
        })
    }

    /// A one-line name for the ledger and for logs: `<program>: <what>`.
    pub fn describe(&self) -> String {
        let what = match &self.target {
            Target::Folder(path) | Target::File(path) => path.display().to_string(),
            Target::Sessions { db, ids } => {
                format!(
                    "{} ({} session(s) of {})",
                    db.display(),
                    ids.len(),
                    self.dir.display()
                )
            }
            Target::Conversation { root, id, .. } => {
                format!("{}/brain/{id} (of {})", root.display(), self.dir.display())
            }
        };
        format!("{}: {what}", self.program)
    }

    /// Deletes it. A record that is already gone is not an error.
    pub fn remove(&self) -> Result<(), String> {
        match &self.target {
            Target::Folder(path) => remove_folder(path),
            Target::File(path) => match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(format!("{}: {err}", path.display())),
            },
            Target::Sessions { db, ids } => remove_sessions(db, ids),
            Target::Conversation { root, id, key } => remove_conversation(root, id, key),
        }
    }
}

/// Finds the history `specs` keep for exactly the folders in `dirs`.
///
/// Every piece found says when it was last written ([`Found::touched`]), so a
/// caller can leave a session that may still be open for a later look
/// ([`Found::settled`]). `roots` say where the programs wrote (their home and
/// data home, never the engine's own).
pub fn find(specs: &[HarnessSpec], roots: &Roots, dirs: &[PathBuf]) -> Vec<Found> {
    let mut wanted: HashMap<PathBuf, PathBuf> = HashMap::new();
    for dir in dirs {
        wanted.insert(norm(dir), dir.clone());
    }
    let mut out = Vec::new();
    for spec in specs {
        let (Some(format), Some(location)) =
            (spec.transcript.format, spec.transcript.location.as_deref())
        else {
            continue;
        };
        let program = spec.id.as_str();
        match format {
            TranscriptFormat::ClaudeJsonl | TranscriptFormat::PiJsonl => {
                folders(program, format, location, roots, dirs, &mut out);
            }
            TranscriptFormat::CodexJsonl => {
                rollouts(program, location, roots, &wanted, &mut out);
            }
            TranscriptFormat::OpencodeSqlite => {
                if let Some(db) = expand_path(location, roots) {
                    databases(program, &db, &wanted, &mut out);
                }
            }
            TranscriptFormat::AntigravityJsonl => {
                if let Some(root) = expand_path(location, roots) {
                    conversations(program, &root, &wanted, &mut out);
                }
            }
            // OpenCode's old folder store: no definition ships it any more, and
            // its sessions are spread over several folders with no cheap way to
            // prove one belongs to a single directory.
            TranscriptFormat::OpencodeStorage => {}
        }
    }
    out
}

/// A path as it resolves on this machine, with a folder that is gone resolved
/// through its nearest existing parent.
fn norm(path: &Path) -> PathBuf {
    canonicalize_existing_prefix(path).unwrap_or_else(|| path.to_path_buf())
}

/// Claude's and pi's history: one folder named for the working directory.
///
/// The folder is the pattern's directory up to its `{cwd_slug}` component, and
/// that component must be the slug alone. A folder name folds several paths onto
/// one name (Claude turns every character that is not a letter or digit into
/// `-`), so a folder is deleted only when no session file in it records another
/// directory.
fn folders(
    program: &str,
    format: TranscriptFormat,
    location: &str,
    roots: &Roots,
    dirs: &[PathBuf],
    out: &mut Vec<Found>,
) {
    for dir in dirs {
        let slug = cwd_slug(format, dir);
        let (location, roots) = relocate(format, location, roots);
        let Some((root, components)) = pattern_parts(&location, &roots, dir, format) else {
            continue;
        };
        let Some(at) = components.iter().position(|part| *part == slug) else {
            continue;
        };
        if components[..=at].iter().any(|part| part.contains('*')) {
            continue;
        }
        let mut folder = root;
        for part in &components[..=at] {
            folder.push(part);
        }
        let Ok(meta) = std::fs::symlink_metadata(&folder) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let Some((newest, bytes, other)) = survey(&folder, dir) else {
            continue;
        };
        if other {
            continue;
        }
        out.push(Found {
            program: program.to_owned(),
            dir: dir.clone(),
            target: Target::Folder(folder),
            bytes,
            touched: newest,
        });
    }
}

/// A location with the program's own directory variable applied: Claude's
/// `CLAUDE_CONFIG_DIR` and Codex's `CODEX_HOME` move the folder a pattern names
/// under `~`. Returns the pattern and the roots to read it against.
fn relocate(format: TranscriptFormat, location: &str, roots: &Roots) -> (String, Roots) {
    let moved = match format {
        TranscriptFormat::ClaudeJsonl => roots
            .claude_config
            .as_ref()
            .zip(location.strip_prefix("~/.claude/")),
        TranscriptFormat::CodexJsonl => roots
            .codex_home
            .as_ref()
            .zip(location.strip_prefix("~/.codex/")),
        _ => None,
    };
    match moved {
        Some((dir, rest)) => (
            format!("~/{rest}"),
            Roots {
                home: dir.clone(),
                ..roots.clone()
            },
        ),
        None => (location.to_owned(), roots.clone()),
    }
}

/// What a folder holds: the newest write in it, its size, and whether any
/// session file in it records a directory other than `dir`.
fn survey(folder: &Path, dir: &Path) -> Option<(Option<SystemTime>, u64, bool)> {
    let me = norm(dir);
    let mut newest: Option<SystemTime> = None;
    let mut bytes = 0u64;
    let mut other = false;
    let mut pending = vec![folder.to_path_buf()];
    while let Some(at) = pending.pop() {
        for entry in std::fs::read_dir(&at).ok()?.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() {
                pending.push(entry.path());
                continue;
            }
            bytes = bytes.saturating_add(meta.len());
            if let Ok(modified) = meta.modified() {
                newest = Some(newest.map_or(modified, |at| at.max(modified)));
            }
            let direct = entry.path().parent() == Some(folder);
            let session = entry.path().extension().is_some_and(|ext| ext == "jsonl");
            if direct
                && session
                && recorded_cwds(&entry.path())
                    .iter()
                    .any(|recorded| norm(Path::new(recorded)) != me)
            {
                other = true;
            }
        }
    }
    Some((newest, bytes, other))
}

/// The `cwd` values a session file's first lines record.
fn recorded_cwds(path: &Path) -> Vec<String> {
    use std::io::BufRead;

    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    std::io::BufReader::new(file)
        .lines()
        .take(HEADER_LINES)
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
        .filter_map(|value| {
            value
                .get("cwd")
                .or_else(|| value.get("payload").and_then(|payload| payload.get("cwd")))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

/// Codex's rollouts: one date tree for every directory, so each rollout is asked
/// which directory its first line names.
fn rollouts(
    program: &str,
    location: &str,
    roots: &Roots,
    wanted: &HashMap<PathBuf, PathBuf>,
    out: &mut Vec<Found>,
) {
    let (location, roots) = relocate(TranscriptFormat::CodexJsonl, location, roots);
    let Some((root, components)) = pattern_parts(
        &location,
        &roots,
        Path::new("/"),
        TranscriptFormat::CodexJsonl,
    ) else {
        return;
    };
    walk(&root, &components, 0, &mut |path| {
        let Some((recorded, _)) = rollout_dir(path) else {
            return;
        };
        let Some(dir) = wanted.get(&norm(&recorded)) else {
            return;
        };
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        out.push(Found {
            program: program.to_owned(),
            dir: dir.clone(),
            target: Target::File(path.to_path_buf()),
            bytes: meta.len(),
            touched: meta.modified().ok(),
        });
    });
}

/// OpenCode's and Kilo's database: the `session` rows whose `directory` is one
/// of the folders.
fn databases(program: &str, db: &Path, wanted: &HashMap<PathBuf, PathBuf>, out: &mut Vec<Found>) {
    if !db.is_file() {
        return;
    }
    let Ok(connection) = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return;
    };
    let _ = connection.busy_timeout(Duration::from_secs(5));
    let Ok(mut statement) = connection.prepare("SELECT id, directory, time_updated FROM session")
    else {
        return;
    };
    let Ok(rows) = statement.query_map((), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<i64>>(2)?,
        ))
    }) else {
        return;
    };
    // Per folder: its session ids and the newest write among them; a folder's
    // sessions go together.
    let mut by_dir: HashMap<PathBuf, (Vec<String>, Option<SystemTime>)> = HashMap::new();
    for (id, directory, updated) in rows.flatten() {
        let Some(directory) = directory.filter(|directory| !directory.is_empty()) else {
            continue;
        };
        let key = norm(Path::new(&directory));
        if !wanted.contains_key(&key) {
            continue;
        }
        let touched = updated
            .and_then(|ms| u64::try_from(ms).ok())
            .map(|ms| SystemTime::UNIX_EPOCH + Duration::from_millis(ms));
        let entry = by_dir.entry(key).or_default();
        entry.0.push(id);
        entry.1 = match (entry.1, touched) {
            (Some(left), Some(right)) => Some(left.max(right)),
            (left, right) => left.or(right),
        };
    }
    for (key, (ids, touched)) in by_dir {
        if let Some(dir) = wanted.get(&key) {
            out.push(Found {
                program: program.to_owned(),
                dir: dir.clone(),
                target: Target::Sessions {
                    db: db.to_path_buf(),
                    ids,
                },
                bytes: 0,
                touched,
            });
        }
    }
}

/// Antigravity: `cache/last_conversations.json` maps a directory to its newest
/// conversation, whose folder is `brain/<id>`.
fn conversations(
    program: &str,
    root: &Path,
    wanted: &HashMap<PathBuf, PathBuf>,
    out: &mut Vec<Found>,
) {
    let Ok(bytes) = std::fs::read(root.join("cache/last_conversations.json")) else {
        return;
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
        return;
    };
    for (key, id) in map {
        let Some(id) = id.as_str().filter(|id| safe_component(id)) else {
            continue;
        };
        let Some(dir) = wanted.get(&norm(Path::new(&key))) else {
            continue;
        };
        let folder = root.join("brain").join(id);
        let (newest, bytes, _) = survey(&folder, dir).unwrap_or((None, 0, false));
        out.push(Found {
            program: program.to_owned(),
            dir: dir.clone(),
            target: Target::Conversation {
                root: root.to_path_buf(),
                id: id.to_owned(),
                key,
            },
            bytes,
            touched: newest,
        });
    }
}

/// Whether `name` is one plain path component.
fn safe_component(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\'])
}

/// Removes a folder, never following a link at its root.
fn remove_folder(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path)
            .map_err(|err| format!("{}: could not be removed: {err}", path.display())),
        Ok(_) => Err(format!("{}: not a folder, left alone", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

/// Deletes sessions, their messages and their parts from a database, in one
/// transaction. A table a version does not have is skipped.
fn remove_sessions(db: &Path, ids: &[String]) -> Result<(), String> {
    let mut connection =
        rusqlite::Connection::open(db).map_err(|err| format!("{}: {err}", db.display()))?;
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(|err| format!("{}: {err}", db.display()))?;
    let tx = connection
        .transaction()
        .map_err(|err| format!("{}: {err}", db.display()))?;
    for id in ids {
        for table in ["part", "message"] {
            // `part` and `message` hold `session_id`; an older schema may lack them.
            let _ = tx.execute(&format!("DELETE FROM {table} WHERE session_id = ?1"), [id]);
        }
        tx.execute("DELETE FROM session WHERE id = ?1", [id])
            .map_err(|err| format!("{}: {err}", db.display()))?;
    }
    tx.commit()
        .map_err(|err| format!("{}: {err}", db.display()))
}

/// Deletes an Antigravity conversation's folder and its cache entry.
fn remove_conversation(root: &Path, id: &str, key: &str) -> Result<(), String> {
    if !safe_component(id) {
        return Err(format!("conversation id {id:?} is not a folder name"));
    }
    remove_folder(&root.join("brain").join(id))?;
    let cache = root.join("cache/last_conversations.json");
    let Ok(bytes) = std::fs::read(&cache) else {
        return Ok(());
    };
    let Ok(Value::Object(mut map)) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(());
    };
    // Only the entry this folder owns, and only while it still names this
    // conversation: a newer conversation of the same directory is not ours.
    if map.get(key).and_then(Value::as_str) != Some(id) {
        return Ok(());
    }
    map.remove(key);
    let text = serde_json::to_vec(&Value::Object(map)).map_err(|err| err.to_string())?;
    let tmp = cache.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|err| format!("{}: {err}", tmp.display()))?;
    std::fs::rename(&tmp, &cache).map_err(|err| format!("{}: {err}", cache.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn specs() -> Vec<HarnessSpec> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/harness");
        crate::spec::load_dir(&dir).unwrap_or_else(|err| panic!("{err}"))
    }

    fn put(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap_or_else(|| panic!("no parent")))
            .unwrap_or_else(|err| panic!("{err}"));
        fs::write(path, text).unwrap_or_else(|err| panic!("{err}"));
    }

    struct Machine {
        home: tempfile::TempDir,
        roots: Roots,
        task: PathBuf,
    }

    fn machine() -> Machine {
        let home = tempfile::tempdir().unwrap_or_else(|err| panic!("{err}"));
        let roots = Roots::at(home.path());
        let task = home.path().join("wt/repo/r1/SHP-7");
        Machine { home, roots, task }
    }

    fn only(found: &[Found], program: &str) -> Vec<Found> {
        found
            .iter()
            .filter(|item| item.program == program)
            .cloned()
            .collect()
    }

    fn find_now(m: &Machine, dirs: &[PathBuf]) -> Vec<Found> {
        find(&specs(), &m.roots, dirs)
    }

    #[test]
    fn claude_folder_of_exactly_that_path_goes_and_no_other() {
        let m = machine();
        let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, &m.task);
        let projects = m.home.path().join(".claude/projects");
        let line = format!("{{\"cwd\":{:?}}}\n", m.task.display().to_string());
        put(&projects.join(&slug).join("a.jsonl"), &line);
        // The coordinator's, the person's own project and a child folder of the task.
        let child = m.task.join("sub");
        let child_slug = cwd_slug(TranscriptFormat::ClaudeJsonl, &child);
        put(&projects.join(&child_slug).join("c.jsonl"), "{}\n");
        put(&projects.join("-Users-me-project/x.jsonl"), "{}\n");

        let found = only(&find_now(&m, std::slice::from_ref(&m.task)), "claude");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].target, Target::Folder(projects.join(&slug)));
        found[0].remove().unwrap_or_else(|err| panic!("{err}"));
        assert!(!projects.join(&slug).exists());
        assert!(projects.join(&child_slug).exists());
        assert!(projects.join("-Users-me-project").exists());
    }

    #[test]
    fn claude_folder_recording_another_directory_is_kept() {
        let m = machine();
        let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, &m.task);
        let projects = m.home.path().join(".claude/projects");
        // A lookalike path folds to the same folder name.
        put(
            &projects.join(&slug).join("a.jsonl"),
            "{\"cwd\":\"/somewhere/else\"}\n",
        );
        assert!(only(&find_now(&m, std::slice::from_ref(&m.task)), "claude").is_empty());
    }

    #[test]
    fn claude_config_dir_moves_the_folder() {
        let mut m = machine();
        let moved = m.home.path().join("cfg");
        m.roots.claude_config = Some(moved.clone());
        let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, &m.task);
        put(&moved.join("projects").join(&slug).join("a.jsonl"), "{}\n");
        let found = only(&find_now(&m, std::slice::from_ref(&m.task)), "claude");
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].target,
            Target::Folder(moved.join("projects").join(slug))
        );
    }

    #[test]
    fn pi_folder_goes() {
        let m = machine();
        let slug = cwd_slug(TranscriptFormat::PiJsonl, &m.task);
        let sessions = m.home.path().join(".pi/agent/sessions");
        put(
            &sessions.join(&slug).join("2099_x.jsonl"),
            &format!(
                "{{\"type\":\"session\",\"cwd\":{:?}}}\n",
                m.task.display().to_string()
            ),
        );
        put(&sessions.join("--Users-me-proj--/y.jsonl"), "{}\n");
        let found = only(&find_now(&m, std::slice::from_ref(&m.task)), "pi");
        assert_eq!(found.len(), 1, "{found:?}");
        found[0].remove().unwrap_or_else(|err| panic!("{err}"));
        assert!(!sessions.join(&slug).exists());
        assert!(sessions.join("--Users-me-proj--").exists());
    }

    #[test]
    fn codex_rollouts_naming_exactly_that_directory_go() {
        let m = machine();
        let day = m.home.path().join(".codex/sessions/2099/01/02");
        let rollout = |cwd: &Path| {
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"cwd\":{:?}}}}}\n",
                cwd.display().to_string()
            )
        };
        put(&day.join("rollout-a.jsonl"), &rollout(&m.task));
        put(
            &day.join("rollout-b.jsonl"),
            &rollout(&m.task.join("child")),
        );
        put(
            &day.join("rollout-c.jsonl"),
            &rollout(Path::new("/Users/me/proj")),
        );
        let found = only(&find_now(&m, std::slice::from_ref(&m.task)), "codex");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].target, Target::File(day.join("rollout-a.jsonl")));
        found[0].remove().unwrap_or_else(|err| panic!("{err}"));
        assert!(!day.join("rollout-a.jsonl").exists());
        assert!(day.join("rollout-b.jsonl").exists());
        assert!(day.join("rollout-c.jsonl").exists());
    }

    fn database(path: &Path, rows: &[(&str, &str)]) {
        fs::create_dir_all(path.parent().unwrap_or_else(|| panic!("no parent")))
            .unwrap_or_else(|err| panic!("{err}"));
        let db = rusqlite::Connection::open(path).unwrap_or_else(|err| panic!("{err}"));
        db.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT NOT NULL, time_updated INTEGER NOT NULL);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, data TEXT NOT NULL);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT NULL, data TEXT NOT NULL);",
        )
        .unwrap_or_else(|err| panic!("{err}"));
        for (id, dir) in rows {
            db.execute("INSERT INTO session VALUES (?1, ?2, 1)", [id, dir])
                .unwrap_or_else(|err| panic!("{err}"));
            db.execute(
                "INSERT INTO message VALUES (?1, ?2, '{}')",
                [format!("m-{id}"), id.to_string()],
            )
            .unwrap_or_else(|err| panic!("{err}"));
            db.execute(
                "INSERT INTO part VALUES (?1, ?2, ?3, '{}')",
                [format!("p-{id}"), format!("m-{id}"), id.to_string()],
            )
            .unwrap_or_else(|err| panic!("{err}"));
        }
    }

    fn count(path: &Path, table: &str) -> i64 {
        rusqlite::Connection::open(path)
            .and_then(|db| db.query_row(&format!("SELECT COUNT(*) FROM {table}"), (), |r| r.get(0)))
            .unwrap_or_else(|err| panic!("{err}"))
    }

    #[test]
    fn opencode_and_kilo_rows_of_exactly_that_directory_go() {
        let m = machine();
        let task = m.task.display().to_string();
        let child = m.task.join("child").display().to_string();
        for (program, db) in [
            (
                "opencode",
                m.home.path().join(".local/share/opencode/opencode.db"),
            ),
            ("kilo", m.home.path().join(".local/share/kilo/kilo.db")),
        ] {
            database(
                &db,
                &[("s1", &task), ("s2", &child), ("s3", "/Users/me/proj")],
            );
            let found = only(&find_now(&m, std::slice::from_ref(&m.task)), program);
            assert_eq!(found.len(), 1, "{program}: {found:?}");
            found[0].remove().unwrap_or_else(|err| panic!("{err}"));
            assert_eq!(count(&db, "session"), 2, "{program}");
            assert_eq!(count(&db, "message"), 2, "{program}");
            assert_eq!(count(&db, "part"), 2, "{program}");
        }
    }

    #[test]
    fn antigravity_conversation_of_that_directory_goes() {
        let m = machine();
        let root = m.home.path().join(".gemini/antigravity-cli");
        put(
            &root.join("brain/conv1/.system_generated/logs/transcript.jsonl"),
            "{}\n",
        );
        put(&root.join("brain/conv2/x"), "{}\n");
        let map = format!(
            "{{{:?}:\"conv1\",\"/Users/me/proj\":\"conv2\"}}",
            m.task.display().to_string()
        );
        put(&root.join("cache/last_conversations.json"), &map);
        let found = only(&find_now(&m, std::slice::from_ref(&m.task)), "antigravity");
        assert_eq!(found.len(), 1, "{found:?}");
        found[0].remove().unwrap_or_else(|err| panic!("{err}"));
        assert!(!root.join("brain/conv1").exists());
        assert!(root.join("brain/conv2").exists());
        let left = fs::read_to_string(root.join("cache/last_conversations.json"))
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(left.contains("conv2") && !left.contains("conv1"), "{left}");
    }

    #[test]
    fn a_session_touched_a_moment_ago_is_left_for_later() {
        let m = machine();
        let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, &m.task);
        put(
            &m.home
                .path()
                .join(".claude/projects")
                .join(&slug)
                .join("a.jsonl"),
            "{}\n",
        );
        let found = find_now(&m, std::slice::from_ref(&m.task));
        assert_eq!(found.len(), 1);
        assert!(!found[0].settled(Duration::from_secs(3600)));
        assert!(found[0].settled(Duration::ZERO));
    }
}
