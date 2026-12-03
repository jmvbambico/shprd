//! Readers for the opencode and kilo conversation records.
//!
//! Both CLIs keep a SQLite database (`~/.local/share/opencode/opencode.db`
//! and `~/.local/share/kilo/kilo.db`). Messages live in `message(id,
//! session_id, time_created, time_updated, data)` with the payload in the
//! `data` column as JSON, and sessions in `session(id, directory, ...)`.
//!
//! The database is opened read-only through a `mode=ro` URI: a watchdog must
//! never be the reason a live CLI's store is locked or migrated.
//!
//! The cut reader is ported from Shepherdr's `provider_cut`
//! (`mods/tasks/bin/herdr_task/provider.py`, commit `a3f327a`, MIT); see
//! `THIRD_PARTY_NOTICES.md`.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension};

use super::{
    Cut, NUDGE_MARK, ReadError, RecordError, SHPRD_MARK, Scan, classify_coded, status_of, truncate,
};

/// The error name opencode uses for a user-cancelled message; not a provider
/// fault, so it is never reported.
const ABORTED: &str = "MessageAbortedError";

/// Scan one opencode or kilo database for the errors of `session_dir`.
///
/// Only messages of sessions whose `directory` is `session_dir`, recorded at
/// or after `since_ms`, are considered; the newest error wins.
pub fn scan_sqlite(db: &Path, session_dir: &Path, since_ms: u64) -> Result<Scan, ReadError> {
    let connection = open_read_only(db)?;
    let directory = session_dir.to_string_lossy().to_string();
    let since = i64::try_from(since_ms).unwrap_or(i64::MAX);
    // One query over message and session, ordered by time: the last error seen
    // is then the newest, whatever order the sessions happen to sit in.
    let mut messages = connection
        .prepare(
            "SELECT m.data, m.time_created FROM message m \
             JOIN session s ON m.session_id = s.id \
             WHERE s.directory = ?1 AND m.time_created >= ?2 \
             ORDER BY m.time_created, m.id",
        )
        .map_err(|e| ReadError::storage(db, e))?;
    let rows = messages
        .query_map((&directory, since), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(|e| ReadError::storage(db, e))?;
    let mut scan = Scan::default();
    for row in rows {
        let (data, created) = row.map_err(|e| ReadError::storage(db, e))?;
        apply_message(&mut scan, &data, created);
    }
    Ok(scan)
}

/// The provider cut a session ends on, or `None` when it carried on.
///
/// opencode and kilo keep the error on the message row itself; a later
/// assistant message, or a person's message that is not shprd's carry-on,
/// means the turn is over. A person's words live in the `part` table, which a
/// database that predates it may not have: the words are then simply absent,
/// which starts the tries again, as any other message from a person does.
pub fn cut_sqlite(db: &Path, session_dir: &Path) -> Result<Option<Cut>, ReadError> {
    let connection = open_read_only(db)?;
    let directory = session_dir.to_string_lossy().to_string();
    // The session is found first, so a pass reads only the messages written
    // since the last one (A18): progress is kept per database and directory
    // and restarts when the newest session is a different one.
    let session: Option<String> = connection
        .query_row(
            &format!(
                "SELECT id FROM session WHERE directory = ?1{} \
                 ORDER BY time_updated DESC LIMIT 1",
                root_only(&connection)
            ),
            (&directory,),
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| ReadError::storage(db, e))?;
    let Some(session) = session else {
        return Ok(None);
    };
    let key = (db.to_path_buf(), directory);
    let kept = cut_progress()
        .lock()
        .ok()
        .and_then(|mut cache| cache.remove(&key))
        .filter(|kept| kept.session == session);
    let mut progress = kept.unwrap_or_else(|| SqliteProgress {
        session: session.clone(),
        created: i64::MIN,
        id: String::new(),
        cut: None,
        tries: 0,
    });
    let mut messages = connection
        .prepare(
            "SELECT m.id, m.data, m.time_created FROM message m \
             WHERE m.session_id = ?1 \
               AND (m.time_created > ?2 OR (m.time_created = ?2 AND m.id > ?3)) \
             ORDER BY m.time_created, m.id",
        )
        .map_err(|e| ReadError::storage(db, e))?;
    let rows = messages
        .query_map((&session, progress.created, &progress.id), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| ReadError::storage(db, e))?;
    let mut cut = progress.cut.take();
    let mut tries = progress.tries;
    // The state just before the newest row: both CLIs write the error (and a
    // person's words) onto a row after inserting it, so the next pass starts
    // from here and reads that row again (MA2, MA27).
    let mut rewind = (progress.created, progress.id.clone(), cut.clone(), tries);
    for row in rows {
        let (id, data, created) = row.map_err(|e| ReadError::storage(db, e))?;
        rewind = (progress.created, progress.id.clone(), cut.clone(), tries);
        progress.created = created;
        progress.id = id.clone();
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&data) else {
            continue;
        };
        let at = value
            .get("time")
            .and_then(|t| t.get("created"))
            .and_then(|v| v.as_i64())
            .and_then(|ms| u64::try_from(ms).ok())
            .unwrap_or_else(|| u64::try_from(created).unwrap_or_default());
        match value.get("role").and_then(|v| v.as_str()) {
            Some("assistant") => {
                let error = value.get("error").filter(|e| !e.is_null());
                let Some(error) = error else {
                    cut = None;
                    continue;
                };
                let name = error
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("error");
                if name == ABORTED {
                    cut = None;
                    continue;
                }
                tries = tries.saturating_add(1);
                let detail = error
                    .get("data")
                    .and_then(|d| d.get("message"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(name);
                cut = Some(Cut {
                    id: id.clone(),
                    kind: classify_coded(name, status_of(Some(error)), detail),
                    message: truncate(detail),
                    at_ms: at,
                    resets_at_ms: None,
                    tries,
                });
            }
            Some("user") => {
                let words = part_text(&connection, &id);
                if words.contains(SHPRD_MARK) {
                    continue;
                }
                cut = None;
                if !words.contains(NUDGE_MARK) {
                    tries = 0;
                }
            }
            _ => {}
        }
    }
    (progress.created, progress.id, progress.cut, progress.tries) = rewind;
    if let Ok(mut cache) = cut_progress().lock() {
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key, progress);
    }
    if let Some(cut) = &mut cut {
        cut.tries = cut.tries.max(1);
    }
    Ok(cut)
}

/// Where the cut reader stopped in one session of one database.
struct SqliteProgress {
    session: String,
    created: i64,
    id: String,
    cut: Option<Cut>,
    tries: u32,
}

/// Progress per `(database, directory)`, bounded so a long-lived process cannot
/// grow it.
fn cut_progress()
-> &'static std::sync::Mutex<std::collections::HashMap<(PathBuf, String), SqliteProgress>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(PathBuf, String), SqliteProgress>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The conversation of one session, latest last, as a handover carries it.
///
/// The message row names who spoke and the `part` rows hold the words; a
/// database without the part table has no text to read, which is `None` rather
/// than an empty chat that would claim the agent said nothing.
pub fn chat_tail_sqlite(db: &Path, session_dir: &Path) -> Result<String, ReadError> {
    let connection = open_read_only(db)?;
    let directory = session_dir.to_string_lossy().to_string();
    // A18: the session is found first and progress is kept per database and
    // directory, so a pass reads only the messages written since the last one.
    // The newest message is read again each pass: its parts may still be
    // arriving after its row was written.
    let session: Option<String> = connection
        .query_row(
            &format!(
                "SELECT id FROM session WHERE directory = ?1{} \
                 ORDER BY time_updated DESC LIMIT 1",
                root_only(&connection)
            ),
            (&directory,),
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| ReadError::storage(db, e))?;
    let Some(session) = session else {
        return Err(ReadError::storage(db, "no message rows to read"));
    };
    let key = (db.to_path_buf(), directory);
    let mut progress = chat_progress()
        .lock()
        .ok()
        .and_then(|mut cache| cache.remove(&key))
        .filter(|kept| kept.session == session)
        .unwrap_or_else(|| ChatProgress {
            session: session.clone(),
            rowid: 0,
            said: std::collections::VecDeque::new(),
            brief_rowid: None,
            seen: false,
            last_rowid: None,
        });
    // The watermark is the table's own monotonic rowid, not a timestamp, so a
    // row committed late (with an older `time_created`) is still after it.
    let mut messages = connection
        .prepare(
            "SELECT m.rowid, m.id, m.data FROM message m \
             WHERE m.session_id = ?1 AND m.rowid >= ?2 \
             ORDER BY m.rowid",
        )
        .map_err(|e| ReadError::storage(db, e))?;
    let rows = messages
        .query_map((&session, progress.rowid), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| ReadError::storage(db, e))?;
    for row in rows {
        let (rowid, id, data) = row.map_err(|e| ReadError::storage(db, e))?;
        #[cfg(test)]
        ROWS_READ.with(|n| n.set(n.get() + 1));
        progress.rowid = rowid;
        // The message read again last pass is replaced, not repeated.
        if progress.last_rowid == Some(rowid) {
            progress.said.pop_back();
            progress.last_rowid = None;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&data) else {
            continue;
        };
        let person = match value.get("role").and_then(|v| v.as_str()) {
            Some("assistant") => false,
            Some("user") => true,
            _ => continue,
        };
        progress.seen = true;
        // The brief row is read again like any newest row; it stays out.
        if progress.brief_rowid == Some(rowid) {
            continue;
        }
        // The first person's message is the brief and is never kept; only the
        // last TAIL_ENTRIES entries are, so the state does not grow (A18).
        if person && progress.brief_rowid.is_none() {
            progress.brief_rowid = Some(rowid);
            continue;
        }
        if progress.said.len() == super::TAIL_ENTRIES {
            progress.said.pop_front();
        }
        progress
            .said
            .push_back((person, part_text(&connection, &id)));
        progress.last_rowid = Some(rowid);
    }
    drop(messages);
    let any = progress.seen;
    let text = super::render_tail(progress.said.iter().cloned().collect());
    if let Ok(mut cache) = chat_progress().lock() {
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key, progress);
    }
    if !any {
        return Err(ReadError::storage(db, "no message rows to read"));
    }
    Ok(text)
}

#[cfg(test)]
thread_local! {
    /// Message rows `chat_tail_sqlite` has read on this thread (test only).
    static ROWS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Where the chat reader stopped in one session of one database.
struct ChatProgress {
    session: String,
    /// The rowid of the newest message row read; the next pass starts there.
    rowid: i64,
    /// The last `TAIL_ENTRIES` entries after the brief.
    said: std::collections::VecDeque<(bool, String)>,
    /// The rowid of the first person's message, which is never kept.
    brief_rowid: Option<i64>,
    /// Whether any message row has been read, for the no-rows error.
    seen: bool,
    /// The rowid of the entry at the back of `said`, read again next pass.
    last_rowid: Option<i64>,
}

/// Chat progress per `(database, directory)`, bounded like the cut progress.
fn chat_progress()
-> &'static std::sync::Mutex<std::collections::HashMap<(PathBuf, String), ChatProgress>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(PathBuf, String), ChatProgress>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The words of one message's parts, or empty when the table or row is absent.
fn part_text(connection: &Connection, message_id: &str) -> String {
    let Ok(mut parts) =
        connection.prepare_cached("SELECT data FROM part WHERE message_id = ?1 ORDER BY id")
    else {
        return String::new();
    };
    let Ok(rows) = parts.query_map((message_id,), |row| row.get::<_, String>(0)) else {
        return String::new();
    };
    rows.filter_map(Result::ok)
        .filter_map(|data| serde_json::from_str::<serde_json::Value>(&data).ok())
        .filter_map(|value| {
            value
                .get("text")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Open `db` read-only, refusing to create or migrate anything.
/// The SQL that keeps a session query to root sessions: a sub-agent's session
/// (opencode and kilo set `parent_id` on it) may be the newest in a directory
/// without being the conversation. A database without the column has none.
fn root_only(connection: &Connection) -> &'static str {
    let has_parent = connection
        .prepare("SELECT 1 FROM pragma_table_info('session') WHERE name = 'parent_id'")
        .and_then(|mut stmt| stmt.exists(()))
        .unwrap_or(false);
    if has_parent {
        " AND parent_id IS NULL"
    } else {
        ""
    }
}

fn open_read_only(db: &Path) -> Result<Connection, ReadError> {
    // `%`, `?` and `#` in a path would end or garble the URI: escape them.
    let escaped = db
        .display()
        .to_string()
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    let uri = format!("file:{escaped}?mode=ro&immutable=0");
    let io = |source: rusqlite::Error| ReadError::Io {
        path: db.to_path_buf(),
        source: std::io::Error::other(source),
    };
    let connection = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(io)?;
    // A writer holding the lock for a moment is waited out, not read as "no
    // record".
    connection
        .busy_timeout(std::time::Duration::from_millis(250))
        .map_err(io)?;
    Ok(connection)
}

/// Fold one message row into `scan`: its activity time and any error it holds.
fn apply_message(scan: &mut Scan, data: &str, created: i64) {
    let Ok(column) = u64::try_from(created) else {
        return;
    };
    scan.last_activity_ms = Some(scan.last_activity_ms.unwrap_or(column).max(column));
    let Ok(value) = serde_json::from_str::<serde_json::Value>(data) else {
        return;
    };
    let at = value
        .get("time")
        .and_then(|t| t.get("created"))
        .and_then(|v| v.as_i64())
        .and_then(|ms| u64::try_from(ms).ok())
        .unwrap_or(column);
    let Some(error) = value.get("error").filter(|e| !e.is_null()) else {
        return;
    };
    let name = error
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("error");
    if name == ABORTED {
        return;
    }
    let detail = error
        .get("data")
        .and_then(|d| d.get("message"))
        .and_then(|v| v.as_str())
        .unwrap_or(name);
    scan.last_error = Some(RecordError {
        kind: classify_coded(name, status_of(Some(error)), detail),
        message: truncate(detail),
        at_ms: Some(at),
        resets_at_ms: None,
    });
}

/// Scan the opencode database for the errors of `session_dir`.
pub fn scan_opencode(db: &Path, session_dir: &Path, since_ms: u64) -> Result<Scan, ReadError> {
    scan_sqlite(db, session_dir, since_ms)
}

/// Scan the kilo database for the errors of `session_dir`.
pub fn scan_kilo(db: &Path, session_dir: &Path, since_ms: u64) -> Result<Scan, ReadError> {
    scan_sqlite(db, session_dir, since_ms)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::{Path, PathBuf};

    use super::*;
    use crate::records::{ErrorKind, NUDGE_MARK, Verdict};

    /// One message row: session id, session directory, created ms, data JSON.
    type Row<'a> = (&'a str, &'a str, i64, &'a str);

    /// Build a database with the opencode/kilo shape and `rows` in it.
    fn fixture(name: &str, rows: &[Row<'_>]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, time_updated INTEGER);
                 CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER,
                    time_updated INTEGER, data TEXT);
                 CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, data TEXT);",
            )
            .unwrap();
        for (index, (session, directory, created, data)) in rows.iter().enumerate() {
            connection
                .execute(
                    "INSERT OR IGNORE INTO session (id, directory, time_updated) VALUES (?1, ?2, ?3)",
                    (session, directory, created),
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO message (id, session_id, time_created, time_updated, data) \
                     VALUES (?1, ?2, ?3, ?3, ?4)",
                    (format!("m{index}"), session, created, data),
                )
                .unwrap();
        }
        (dir, path)
    }

    const OLD: &str = r#"{"time":{"created":1788220800000},"error":{"name":"APIError","data":{"message":"rate limit"}}}"#;
    const AUTH: &str = r#"{"time":{"created":1793073600000},"error":{"name":"APIError","data":{"message":"401 Unauthorized: invalid api key"}}}"#;
    const QUOTA: &str = r#"{"time":{"created":1793077200000},"error":{"name":"UnknownError","data":{"message":"insufficient credit"}}}"#;
    const ABORTED_ROW: &str = r#"{"time":{"created":1793080800000},"error":{"name":"MessageAbortedError","data":{"message":"aborted by user"}}}"#;

    #[test]
    fn keeps_the_newest_error_of_the_matching_directory() {
        let worktree = Path::new("/tmp/worktree");
        let (_dir, path) = fixture(
            "opencode.db",
            &[
                ("s0", "/tmp/worktree", 1_788_220_800_000, OLD),
                ("s1", "/tmp/worktree", 1_793_073_600_000, AUTH),
                ("s1", "/tmp/worktree", 1_793_077_200_000, QUOTA),
                ("s1", "/tmp/worktree", 1_793_080_800_000, ABORTED_ROW),
                ("s2", "/tmp/elsewhere", 1_799_000_000_000, QUOTA),
                ("s1", "/tmp/worktree", 1_793_084_400_000, "not json"),
            ],
        );
        let scan = scan_sqlite(&path, worktree, 1_792_972_800_000).unwrap();
        let error = scan.last_error.unwrap();
        assert_eq!(error.kind, ErrorKind::Quota);
        assert_eq!(error.message, "insufficient credit");
        assert_eq!(error.at_ms, Some(1_793_077_200_000));
        assert_eq!(scan.last_activity_ms, Some(1_793_084_400_000));
    }

    #[test]
    fn ignores_everything_before_the_cutoff() {
        let worktree = Path::new("/tmp/worktree");
        let (_dir, path) = fixture(
            "kilo.db",
            &[("s1", "/tmp/worktree", 1_793_073_600_000, AUTH)],
        );
        let scan = scan_kilo(&path, worktree, 1_800_000_000_000).unwrap();
        assert!(scan.last_error.is_none());
        assert!(scan.last_activity_ms.is_none());

        let scan = scan_opencode(&path, worktree, 0).unwrap();
        assert_eq!(scan.last_error.unwrap().kind, ErrorKind::Auth);
    }

    #[test]
    fn the_newest_error_wins_across_sessions() {
        let worktree = Path::new("/tmp/worktree");
        // The session inserted first holds the newer error, so scanning
        // sessions one by one would let the later, older error win.
        let (_dir, path) = fixture(
            "opencode.db",
            &[
                ("newer", "/tmp/worktree", 1_793_077_200_000, QUOTA),
                ("older", "/tmp/worktree", 1_793_073_600_000, AUTH),
            ],
        );
        let scan = scan_sqlite(&path, worktree, 0).unwrap();
        let error = scan.last_error.unwrap();
        assert_eq!(error.kind, ErrorKind::Quota);
        assert_eq!(error.message, "insufficient credit");
        assert_eq!(error.at_ms, Some(1_793_077_200_000));
    }

    /// Add the words of user message `m<index>` to a fixture database.
    fn add_words(path: &Path, index: usize, text: &str) {
        let connection = Connection::open(path).unwrap();
        let data = serde_json::json!({"type": "text", "text": text}).to_string();
        connection
            .execute(
                "INSERT INTO part (id, message_id, data) VALUES (?1, ?2, ?3)",
                (format!("p{index}"), format!("m{index}"), data),
            )
            .unwrap();
    }

    /// An assistant message row with an error, or a plain answer when `error` is None.
    fn assistant(created: i64, error: Option<(&str, &str)>) -> String {
        match error {
            Some((name, message)) => serde_json::json!({
                "role": "assistant",
                "time": {"created": created},
                "error": {"name": name, "data": {"message": message}},
            })
            .to_string(),
            None => serde_json::json!({
                "role": "assistant",
                "time": {"created": created},
            })
            .to_string(),
        }
    }

    fn user(created: i64) -> String {
        serde_json::json!({"role": "user", "time": {"created": created}}).to_string()
    }

    #[test]
    fn a_cut_is_classified_per_error_class() {
        let worktree = Path::new("/tmp/worktree");
        let cases = [
            (
                "APIError",
                "rate limit reached",
                ErrorKind::RateLimit,
                Verdict::Passing,
                "Rate limited",
            ),
            (
                "UnknownError",
                "insufficient credit",
                ErrorKind::Quota,
                Verdict::Lasting,
                "Out of allowance",
            ),
            (
                "APIError",
                "401 Unauthorized: invalid api key",
                ErrorKind::Auth,
                Verdict::Lasting,
                "Signed out",
            ),
            (
                "APIError",
                "server overloaded",
                ErrorKind::Overloaded,
                Verdict::Passing,
                "Provider overloaded",
            ),
            (
                "APIError",
                "invalid request",
                ErrorKind::Other,
                Verdict::Lasting,
                "Provider error",
            ),
        ];
        for (name, message, kind, verdict, reason) in cases {
            let data = assistant(1_793_073_600_000, Some((name, message)));
            let (_dir, path) = fixture(
                "opencode.db",
                &[("s1", "/tmp/worktree", 1_793_073_600_000, &data)],
            );
            let cut = cut_sqlite(&path, worktree).unwrap().expect("a cut");
            assert_eq!(cut.kind, kind, "{message}");
            assert_eq!(cut.verdict(), verdict, "{message}");
            assert_eq!(cut.reason(), reason, "{message}");
        }
    }

    #[test]
    fn a_later_answer_ends_the_cut() {
        let worktree = Path::new("/tmp/worktree");
        let error = assistant(1_793_073_600_000, Some(("APIError", "rate limit reached")));
        let answer = assistant(1_793_074_000_000, None);
        let (_dir, path) = fixture(
            "opencode.db",
            &[
                ("s1", "/tmp/worktree", 1_793_073_600_000, &error),
                ("s1", "/tmp/worktree", 1_793_074_000_000, &answer),
            ],
        );
        assert!(cut_sqlite(&path, worktree).unwrap().is_none());
    }

    #[test]
    fn tries_count_cut_turns_since_a_person_wrote() {
        let worktree = Path::new("/tmp/worktree");
        let error = assistant(1_793_073_600_000, Some(("APIError", "server overloaded")));
        let nudge_words = format!("Carry on: {NUDGE_MARK} (provider overloaded)");
        let (_dir, path) = fixture(
            "kilo.db",
            &[
                ("s1", "/tmp/worktree", 1_793_073_600_000, &error),
                (
                    "s1",
                    "/tmp/worktree",
                    1_793_073_600_100,
                    &user(1_793_073_600_100),
                ),
                ("s1", "/tmp/worktree", 1_793_074_000_000, &error),
            ],
        );
        add_words(&path, 1, &nudge_words);
        assert_eq!(cut_sqlite(&path, worktree).unwrap().unwrap().tries, 2);

        let person = r#"{"role":"user","time":{"created":1793074200000}}"#;
        let third = assistant(1_793_075_000_000, Some(("APIError", "server overloaded")));
        let (_dir, path) = fixture(
            "kilo.db",
            &[
                ("s1", "/tmp/worktree", 1_793_073_600_000, &error),
                (
                    "s1",
                    "/tmp/worktree",
                    1_793_073_600_100,
                    &user(1_793_073_600_100),
                ),
                ("s1", "/tmp/worktree", 1_793_074_000_000, &error),
                ("s1", "/tmp/worktree", 1_793_074_100_000, person),
                ("s1", "/tmp/worktree", 1_793_075_000_000, &third),
            ],
        );
        add_words(&path, 1, &nudge_words);
        add_words(&path, 3, "try again");
        assert_eq!(cut_sqlite(&path, worktree).unwrap().unwrap().tries, 1);
    }

    /// MA2: both CLIs write the error onto the assistant row after inserting it.
    #[test]
    fn audit_error_written_in_place_after_a_pass_is_seen() {
        let worktree = Path::new("/tmp/worktree");
        let plain = assistant(1_793_073_600_000, None);
        let (_dir, path) = fixture(
            "kilo.db",
            &[("s1", "/tmp/worktree", 1_793_073_600_000, &plain)],
        );
        assert!(cut_sqlite(&path, worktree).unwrap().is_none());
        let failed = assistant(1_793_073_600_000, Some(("APIError", "server overloaded")));
        Connection::open(&path)
            .unwrap()
            .execute("UPDATE message SET data = ?1 WHERE id = 'm0'", (&failed,))
            .unwrap();
        let cut = cut_sqlite(&path, worktree).unwrap().expect("cut missed");
        assert_eq!(cut.tries, 1);
        // Reading again must not count the same row twice.
        assert_eq!(cut_sqlite(&path, worktree).unwrap().unwrap().tries, 1);
    }

    /// MA27: a person's row read before its parts are written keeps the tries.
    #[test]
    fn a_person_row_read_before_its_words_does_not_reset_the_tries() {
        let worktree = Path::new("/tmp/worktree");
        let error = assistant(1_793_073_600_000, Some(("APIError", "server overloaded")));
        let (_dir, path) = fixture(
            "kilo.db",
            &[
                ("s1", "/tmp/worktree", 1_793_073_600_000, &error),
                (
                    "s1",
                    "/tmp/worktree",
                    1_793_073_600_100,
                    &user(1_793_073_600_100),
                ),
            ],
        );
        // The row is there, its words are not yet.
        assert!(cut_sqlite(&path, worktree).unwrap().is_none());
        add_words(&path, 1, &format!("Carry on: {NUDGE_MARK}"));
        Connection::open(&path)
            .unwrap()
            .execute(
                "INSERT INTO message (id, session_id, time_created, time_updated, data) \
                 VALUES ('m9', 's1', 1793074000000, 1793074000000, ?1)",
                (&error,),
            )
            .unwrap();
        assert_eq!(cut_sqlite(&path, worktree).unwrap().unwrap().tries, 2);
    }

    /// A18: a second pass reads only the messages written since the first.
    #[test]
    fn a_second_cut_read_looks_only_at_new_messages() {
        let worktree = Path::new("/tmp/worktree");
        let error = assistant(1_793_073_600_000, Some(("APIError", "server overloaded")));
        let (_dir, path) = fixture(
            "kilo.db",
            &[("s1", "/tmp/worktree", 1_793_073_600_000, &error)],
        );
        assert_eq!(cut_sqlite(&path, worktree).unwrap().unwrap().tries, 1);
        let connection = Connection::open(&path).unwrap();
        connection
            .execute(
                "INSERT INTO message (id, session_id, time_created, time_updated, data) \
                 VALUES ('m9', 's1', 1793074000000, 1793074000000, ?1)",
                (&assistant(
                    1_793_074_000_000,
                    Some(("APIError", "server overloaded")),
                ),),
            )
            .unwrap();
        assert_eq!(cut_sqlite(&path, worktree).unwrap().unwrap().tries, 2);
        // The first message is gone from the file: a read from the top would
        // count one try, so two shows that only the new rows were read.
        connection
            .execute("DELETE FROM message WHERE id = 'm0'", ())
            .unwrap();
        assert_eq!(cut_sqlite(&path, worktree).unwrap().unwrap().tries, 2);
    }

    /// A18: a second chat pass reads the newest message again and the new ones,
    /// not the whole session; the words of a message that grew are picked up.
    #[test]
    fn a_second_chat_pass_reads_only_new_rows() {
        let worktree = Path::new("/tmp/worktree");
        let rows: Vec<_> = (0..200)
            .map(|i| {
                let at = 1_793_073_000_000 + i;
                let data = if i % 2 == 0 {
                    user(at)
                } else {
                    assistant(at, None)
                };
                ("s1", "/tmp/worktree", at, data)
            })
            .collect();
        let refs: Vec<_> = rows
            .iter()
            .map(|(a, b, c, d)| (*a, *b, *c, d.as_str()))
            .collect();
        let (_dir, path) = fixture("opencode.db", &refs);
        add_words(&path, 199, "first words");
        ROWS_READ.with(|n| n.set(0));
        let first = chat_tail_sqlite(&path, worktree).unwrap();
        assert_eq!(ROWS_READ.with(|n| n.get()), 200);
        assert!(first.contains("first words"), "{first}");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute(
                "INSERT INTO part (id, message_id, data) VALUES ('p-late', (SELECT id FROM message ORDER BY time_created DESC, id DESC LIMIT 1), ?1)",
                (r#"{"text":"late words"}"#,),
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES ('m999', 's1', 1793073999000, 1793073999000, ?1)",
                (&user(1_793_073_999_000),),
            )
            .unwrap();
        ROWS_READ.with(|n| n.set(0));
        let second = chat_tail_sqlite(&path, worktree).unwrap();
        // Before the fix: 201 rows. After: the newest old row and the new one.
        assert_eq!(ROWS_READ.with(|n| n.get()), 2);
        assert!(second.contains("late words"), "{second}");
        assert!(second.contains("person:"), "{second}");
    }

    /// A row committed late, with an older timestamp than the newest one read,
    /// is still picked up: the watermark is the rowid, not the time.
    #[test]
    fn a_late_committed_row_with_an_older_time_is_not_skipped() {
        let worktree = Path::new("/tmp/worktree");
        let (_dir, path) = fixture(
            "opencode.db",
            &[
                (
                    "s1",
                    "/tmp/worktree",
                    1_793_073_600_000,
                    &user(1_793_073_600_000),
                ),
                (
                    "s1",
                    "/tmp/worktree",
                    1_793_073_900_000,
                    &assistant(1_793_073_900_000, None),
                ),
            ],
        );
        add_words(&path, 1, "newest words");
        assert!(
            chat_tail_sqlite(&path, worktree)
                .unwrap()
                .contains("newest words")
        );
        let connection = Connection::open(&path).unwrap();
        // Older time_created and an id that sorts before the newest.
        connection
            .execute(
                "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES ('a0', 's1', 1793073700000, 1793073700000, ?1)",
                (&assistant(1_793_073_700_000, None),),
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO part (id, message_id, data) VALUES ('p-a0', 'a0', ?1)",
                (r#"{"text":"late arrival"}"#,),
            )
            .unwrap();
        let tail = chat_tail_sqlite(&path, worktree).unwrap();
        assert!(tail.contains("late arrival"), "{tail}");
    }

    /// The kept state is the last TAIL_ENTRIES entries, not the whole session.
    #[test]
    fn the_chat_progress_keeps_only_the_tail() {
        let worktree = Path::new("/tmp/worktree");
        let rows: Vec<_> = (0..100)
            .map(|i| {
                let at = 1_793_073_000_000 + i;
                (
                    "s1",
                    "/tmp/worktree",
                    at,
                    if i % 2 == 0 {
                        user(at)
                    } else {
                        assistant(at, None)
                    },
                )
            })
            .collect();
        let refs: Vec<_> = rows
            .iter()
            .map(|(a, b, c, d)| (*a, *b, *c, d.as_str()))
            .collect();
        let (_dir, path) = fixture("opencode.db", &refs);
        chat_tail_sqlite(&path, worktree).unwrap();
        let key = (path.clone(), worktree.to_string_lossy().to_string());
        let kept = chat_progress()
            .lock()
            .unwrap()
            .get(&key)
            .map(|p| p.said.len());
        assert_eq!(kept, Some(super::super::TAIL_ENTRIES));
    }

    #[test]
    fn a_chat_tail_skips_the_brief_and_keeps_the_conversation() {
        let worktree = Path::new("/tmp/worktree");
        let (_dir, path) = fixture(
            "opencode.db",
            &[
                (
                    "s1",
                    "/tmp/worktree",
                    1_793_073_600_000,
                    &user(1_793_073_600_000),
                ),
                (
                    "s1",
                    "/tmp/worktree",
                    1_793_073_700_000,
                    &assistant(1_793_073_700_000, None),
                ),
                (
                    "s1",
                    "/tmp/worktree",
                    1_793_073_800_000,
                    &user(1_793_073_800_000),
                ),
            ],
        );
        add_words(&path, 0, "the brief");
        add_words(&path, 2, "carry on");
        let tail = chat_tail_sqlite(&path, worktree).unwrap();
        assert!(!tail.contains("the brief"), "{tail}");
        assert!(tail.contains("person: carry on"), "{tail}");
    }

    #[test]
    fn reports_a_missing_database_as_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.db");
        assert!(matches!(
            scan_sqlite(&missing, dir.path(), 0),
            Err(ReadError::Io { .. })
        ));
    }

    /// NA26: the newest session of a directory may be a sub-agent's; the cut is
    /// read from the root session.
    #[test]
    fn a_sub_agents_session_is_not_the_conversation() {
        let error = assistant(1_793_073_600_000, Some(("APIError", "401 invalid api key")));
        let (_dir, path) = fixture("opencode.db", &[("root", "/w", 1_793_073_600_000, &error)]);
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch("ALTER TABLE session ADD COLUMN parent_id TEXT;")
            .unwrap();
        connection
            .execute(
                "INSERT INTO session (id, directory, time_updated, parent_id) VALUES ('sub', '/w', 1793073700000, 'root')",
                (),
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES ('ms', 'sub', 1793073700000, 1793073700000, ?1)",
                (r#"{"role":"assistant","time":{"created":1793073700000}}"#,),
            )
            .unwrap();
        drop(connection);
        let cut = cut_sqlite(&path, Path::new("/w"))
            .unwrap()
            .expect("root's cut");
        assert_eq!(cut.kind, ErrorKind::Auth);
    }
}
