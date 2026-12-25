//! Reading an agent's own record as a conversation.
//!
//! Every supported CLI already keeps a record of what it did: the watchdog
//! reads it for provider errors ([`shprd_watch`]'s `records`), and this module
//! reads the same files for the chat. The two questions are different — an
//! error reader wants the newest failure out of a whole record, a chat wants the
//! person's words, the agent's words and a summary of what it ran, in order —
//! so the shapes here are a transcript's rather than an error reader's.
//!
//! # Where and how, from the table
//!
//! A harness says both facts in its `[transcript]` section
//! ([`crate::spec::TranscriptSpec`]): the [`TranscriptFormat`] says how to read
//! one session, and the location pattern says where that session lives. Nothing
//! here knows a program by name, so a CLI that moves its files is a table change
//! (`data/harness/*.toml`) rather than a release.
//!
//! The location is the same pattern language a harness's `[records]` location
//! uses — `~`, `{cwd_slug}`, `{session}`, `{yyyy}`, `{mm}`, `{dd}` and `*` — with
//! two additions: for a chat, the session is often one the service did not start
//! and has no id for, so the placeholders and `*` are matched as wildcards when
//! looking; and `{data_home}` names the XDG data home a CLI writes under, which
//! is `<home>/.local/share` only while `$XDG_DATA_HOME` is unset (OpenCode and
//! kilo both resolve it). `{cwd_slug}` is the program's own name for a working
//! directory, because Claude Code and pi fold a path into a folder name
//! differently ([`cwd_slug`]).
//!
//! # Whose home
//!
//! A record is the CLI's own file, so it is looked for under the roots *that
//! process* had: the real `HOME` it inherits (shprd never rewrites it — `HOME`
//! is a protected variable, [`crate::env`]) and its XDG data home. That is
//! [`Roots`], and it is deliberately not the engine's home: a service whose
//! `SHPRD_HOME` is somewhere else still reads the transcripts the agents wrote,
//! because no CLI has ever written one under `SHPRD_HOME`.
//!
//! # The common shape
//!
//! A [`Message`] is one of three things a person reads: what they said
//! ([`Role::User`]), what the agent said ([`Role::Assistant`]) and, kept with
//! the reply rather than as a row of their own, the [`ToolCall`]s the agent ran.
//! A tool's output is not in the transcript: it belongs to a row that is opened,
//! not to the conversation's shape, and it is often kilobytes a panel never
//! shows.
//!
//! # Reading in pieces
//!
//! [`Transcript::read`] takes a cursor and answers what came after it, so a long
//! session is read once and then followed. A JSONL record's cursor is a byte
//! offset into that file: only what was appended is parsed, a half-written last
//! line is left for the next read, and a file that was replaced or truncated
//! starts over rather than seeking past its end. OpenCode keeps a session as a
//! row in a database (or, before 1.18, one file a message and a folder of parts
//! for each message), so its cursor is the index of the next message to deliver
//! and only the new parts are read.
//!
//! One read is bounded ([`MAX_BYTES`], [`MAX_MESSAGES`]) so a first look at a
//! long session answers quickly; [`Page::more`] says another call has work to
//! do.
//!
//! The formats are ported from Shepherdr's own chat reader.
//!
//! - Source: <https://github.com/eliasstravik/shepherdr>
//! - Paths: `core/chat-log.js` (`LOG`, the line kinds it keeps and the shapes it
//!   reads them from) and `core/chat-reader.js` (`ChatReader.pull`, the
//!   newest-page-then-what-it-gained shape)
//! - Commit: `a3f327a` (tag `v3.1.34`)
//! - License: MIT — Copyright (c) 2026 Elias Stravik

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::Value;

use crate::spec::{TranscriptFormat, TranscriptSpec};

/// How much of a JSONL record one read parses at most.
///
/// It is a page, not the whole file: the first look at a long session must
/// answer a panel quickly, and `Page::more` says to come back for the rest.
pub const MAX_BYTES: usize = 512 * 1024;

/// How many messages one read answers at most.
pub const MAX_MESSAGES: usize = 200;

/// Who said a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The person.
    User,
    /// The agent.
    Assistant,
    /// What shprd's service told the agent: a task's news, typed into the
    /// conversation as `<shprd-news>` lines and shown as plain news lines.
    News,
}

impl Role {
    /// The word a client shows, which is also its JSON spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::News => "news",
        }
    }
}

/// One tool the agent ran, summarised to what a chat row shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// The program's own name for the tool, e.g. `Bash`.
    pub name: String,
    /// One line of what it ran or read, already cut short.
    pub summary: String,
}

/// One message of a conversation, in the shape every program's record folds to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Who said it.
    pub role: Role,
    /// The words, with a program's own markup removed. May be empty when the
    /// message is tool calls only.
    pub text: String,
    /// The tools the agent ran as part of this reply, in order.
    pub tools: Vec<ToolCall>,
    /// When the program recorded it, in ms since the epoch, when it did.
    pub at_ms: Option<i64>,
    /// The files the person attached, as absolute paths, in order. Empty for a
    /// message that carried none.
    pub attachments: Vec<String>,
    /// The line named attached files (shprd's note, or Claude's `[Image #N]`)
    /// but not where they are: the program records the paths on a line of their
    /// own, right after, which [`fold_attachments`] joins to this message.
    pub awaits_files: bool,
}

impl Message {
    /// Whether there is nothing a person would read.
    fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self.tools.is_empty()
            && self.attachments.is_empty()
            && !self.awaits_files
    }
}

/// One choice of a question the agent put to the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionOption {
    /// The choice as the dialog shows it.
    pub label: String,
    /// What choosing it means; may be empty.
    pub description: String,
    /// The preview the dialog shows beside it when it is focused (markdown or
    /// plain text, kept as written); empty when the option has none.
    pub preview: String,
}

/// One question of a dialog the agent is waiting on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// The short tag over the question (`Host`); may be empty.
    pub header: String,
    /// The question itself.
    pub question: String,
    /// Whether more than one choice may be picked.
    pub multi_select: bool,
    /// The choices, in the order the dialog numbers them.
    pub options: Vec<QuestionOption>,
}

/// A question tool call the agent made that has no answer in its record yet:
/// its terminal shows the dialog and waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingQuestion {
    /// The tool call's own id, which names this question until it is answered.
    pub id: String,
    /// The dialog's questions, in order (almost always one).
    pub questions: Vec<Question>,
}

/// The question a Claude Code record is waiting on, read from `bytes` (a whole
/// record or its tail): the last `AskUserQuestion` call that no `tool_result`
/// answers and no later reply follows. Lines that do not parse are skipped.
pub fn claude_pending_question(bytes: &[u8]) -> Option<PendingQuestion> {
    let mut pending: Option<PendingQuestion> = None;
    for raw in bytes.split(|byte| *byte == b'\n') {
        let Ok(value) = serde_json::from_slice::<Value>(raw) else {
            continue;
        };
        if value.get("isSidechain") == Some(&Value::Bool(true)) {
            continue;
        }
        let Some(blocks) = value
            .get("message")
            .and_then(|message| message.get("content"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                // Any later assistant line means the agent went on: it was answered.
                pending = blocks.iter().find_map(|block| {
                    (block.get("type").and_then(Value::as_str) == Some("tool_use")
                        && block.get("name").and_then(Value::as_str) == Some("AskUserQuestion"))
                    .then(|| question_of(block))
                    .flatten()
                });
            }
            Some("user") => {
                let answered = blocks.iter().any(|block| {
                    block.get("type").and_then(Value::as_str) == Some("tool_result")
                        && pending.as_ref().is_some_and(|ask| {
                            block.get("tool_use_id").and_then(Value::as_str) == Some(&ask.id)
                        })
                });
                if answered {
                    pending = None;
                }
            }
            _ => {}
        }
    }
    pending
}

/// The answer a Claude Code record holds for the `AskUserQuestion` call whose
/// first question reads `question`, when the person answered it in the
/// terminal and the agent carried on.
///
/// Only the latest call asking that question counts, so an older identical
/// question that was answered does not close a newer one still waiting. A
/// declined dialog (a `tool_result` flagged as an error) is no answer. The
/// answer is the person's choice or words for that question, taken out of the
/// tool's `User has answered your questions: "Q"="A"` result; a result in
/// another shape is returned whole. Lines that do not parse are skipped.
pub fn claude_answered_question(bytes: &[u8], question: &str, raised_at_ms: u64) -> Option<String> {
    // Cheap pre-check on the raw text: a card no dialog in the record asks
    // (one the server or `shprd ask raise` made) costs no JSON parsing.
    let needle = serde_json::to_string(question.trim()).ok()?;
    let needle = needle.trim_matches('"').as_bytes().to_vec();
    if !bytes
        .windows(needle.len().max(1))
        .any(|window| window == needle.as_slice())
    {
        return None;
    }
    let mut call: Option<String> = None;
    let mut answer: Option<String> = None;
    for raw in bytes.split(|byte| *byte == b'\n') {
        let Ok(value) = serde_json::from_slice::<Value>(raw) else {
            continue;
        };
        if value.get("isSidechain") == Some(&Value::Bool(true)) {
            continue;
        }
        let Some(blocks) = value
            .get("message")
            .and_then(|message| message.get("content"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) != Some("tool_use")
                        || block.get("name").and_then(Value::as_str) != Some("AskUserQuestion")
                    {
                        continue;
                    }
                    let asks_it = question_of(block).is_some_and(|ask| {
                        ask.questions
                            .first()
                            .is_some_and(|first| first.question == question.trim())
                    });
                    if asks_it {
                        // A dialog is the card's own only when it was asked
                        // about when the card was raised; an older, already
                        // answered dialog of the same words is not.
                        let near = value
                            .get("timestamp")
                            .and_then(Value::as_str)
                            .and_then(iso_ms)
                            .is_none_or(|at| {
                                at.abs_diff(raised_at_ms as i64) <= ASK_RAISE_WINDOW_MS
                            });
                        call = near
                            .then(|| block.get("id").and_then(Value::as_str).map(str::to_owned))
                            .flatten();
                        answer = None;
                    }
                }
            }
            Some("user") => {
                let Some(id) = call.as_deref() else {
                    continue;
                };
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) != Some("tool_result")
                        || block.get("tool_use_id").and_then(Value::as_str) != Some(id)
                        || block.get("is_error") == Some(&Value::Bool(true))
                    {
                        continue;
                    }
                    answer = answer_text(block.get("content"), question);
                }
            }
            _ => {}
        }
    }
    answer
}

/// How far apart, in ms, a dialog and the card raised for it may be.
const ASK_RAISE_WINDOW_MS: u64 = 120_000;

/// The words of a question tool's result: the answer to `question` when the
/// result names it, else the whole text.
fn answer_text(content: Option<&Value>, question: &str) -> Option<String> {
    let text = match content? {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let marker = format!("\"{}\"=\"", question.trim());
    let picked = match text.find(&marker) {
        Some(at) => {
            let rest = &text[at + marker.len()..];
            // The next question's entry starts `", "Q"="`; an answer's own
            // `", "` is not that.
            let end = match rest.find("\"=\"") {
                Some(next) => rest[..next].rfind("\", \"").unwrap_or(next),
                None => rest
                    .find("\". You can")
                    .or_else(|| rest.rfind('"'))
                    .unwrap_or(rest.len()),
            };
            rest[..end].to_owned()
        }
        None => text,
    };
    let picked = picked.trim().to_owned();
    (!picked.is_empty()).then_some(picked)
}

/// An option's preview as written (its line breaks and indentation matter), or
/// empty when it has none.
fn preview_of(option: &Value) -> String {
    option
        .get("preview")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim_matches('\n')
        .trim_end()
        .to_owned()
}

/// One `AskUserQuestion` tool_use block as a pending question.
fn question_of(block: &Value) -> Option<PendingQuestion> {
    let id = block.get("id")?.as_str()?.to_owned();
    let text = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let questions: Vec<Question> = block
        .get("input")?
        .get("questions")?
        .as_array()?
        .iter()
        .map(|question| Question {
            header: text(question, "header"),
            question: text(question, "question"),
            multi_select: question.get("multiSelect") == Some(&Value::Bool(true)),
            options: question
                .get("options")
                .and_then(Value::as_array)
                .map(|options| {
                    options
                        .iter()
                        .map(|option| QuestionOption {
                            label: text(option, "label"),
                            description: text(option, "description"),
                            preview: preview_of(option),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
        .filter(|question| !question.question.is_empty())
        .collect();
    (!questions.is_empty()).then_some(PendingQuestion { id, questions })
}

/// What one read answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// The messages after the cursor, oldest first.
    pub messages: Vec<Message>,
    /// Where to ask from next.
    pub cursor: String,
    /// Whether the record had more to give when the page filled up.
    pub more: bool,
    /// Where to ask (with [`Transcript::read_before`]) for the messages written
    /// before this page, or `None` when the page starts at the record's start.
    pub older: Option<String>,
}

/// One session's record, found and ready to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    format: TranscriptFormat,
    session: String,
    source: Source,
}

/// Where a located session's bytes are.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    /// One file, read from a byte offset: the JSONL programs.
    File(PathBuf),
    /// OpenCode's storage folder, where a session is a folder of message files
    /// and each message a folder of parts.
    Store { root: PathBuf, session: String },
    /// OpenCode's database, where a session's messages and their parts are rows.
    Database { path: PathBuf, session: String },
}

/// A transcript that could not be read.
#[derive(Debug, thiserror::Error)]
pub enum TranscriptError {
    /// The record's file could not be opened or read.
    #[error("failed to read the transcript {path}: {source}")]
    Read {
        /// The file that failed.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A store's folder could not be listed.
    #[error("failed to list the transcript folder {path}: {source}")]
    List {
        /// The folder that failed.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}

impl Transcript {
    /// The session's own name: the record's file stem, or OpenCode's session id.
    pub fn session(&self) -> &str {
        &self.session
    }

    /// How the record is read.
    pub fn format(&self) -> TranscriptFormat {
        self.format
    }

    /// The file the session is read from, when it is one file.
    pub fn path(&self) -> Option<&Path> {
        match &self.source {
            Source::File(path) => Some(path),
            Source::Store { .. } | Source::Database { .. } => None,
        }
    }

    /// Whether the session is a folder of JSON files, which keeps no write time
    /// at all. A file or database whose write time cannot be read is not this:
    /// it is unreadable, and a reader must not take it for settled.
    pub fn is_folder_store(&self) -> bool {
        matches!(self.source, Source::Store { .. })
    }

    /// When the session was last written, in ms since the epoch: the file's
    /// modification time, or for a database session the newest `time_updated`
    /// of its message and part rows. `None` when it cannot be told (a folder
    /// store, a file or database that cannot be read).
    ///
    /// A reader that wants a session's final word waits until this is a while
    /// ago: a record still being written is a turn still under way.
    pub fn last_written_ms(&self) -> Option<u64> {
        match &self.source {
            Source::File(path) => std::fs::metadata(path)
                .ok()?
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|d| u64::try_from(d.as_millis()).ok()),
            Source::Database { path, session } => {
                let connection = open_ro(path)?;
                let newest: Option<i64> = connection
                    .query_row(
                        "SELECT MAX(t) FROM (\
                         SELECT MAX(time_updated) AS t FROM message WHERE session_id = ?1 \
                         UNION ALL \
                         SELECT MAX(time_updated) AS t FROM part WHERE session_id = ?1)",
                        (session,),
                        |row| row.get(0),
                    )
                    .ok()?;
                newest.and_then(|ms| u64::try_from(ms).ok())
            }
            Source::Store { .. } => None,
        }
    }

    /// Find the newest session `format`/`location` describes for `cwd`.
    ///
    /// A program whose files for this directory are not there answers `None`:
    /// an agent that has not written a session yet has nothing to show, which is
    /// an ordinary answer rather than a failure. Codex's rollouts live in a date
    /// tree shared by every directory, so each candidate is asked which
    /// directory it belongs to rather than trusted by its name.
    pub fn locate(spec: &TranscriptSpec, home: &Path, cwd: &Path) -> Option<Transcript> {
        Self::locate_in(spec, &Roots::at(home), cwd)
    }

    /// [`Transcript::locate`], with the home *and* the data home the CLI ran
    /// with handed in.
    ///
    /// A transcript is the CLI's own file, so it is looked for under the roots
    /// that CLI had — the real `HOME` it inherits and its XDG data home — never
    /// under the engine's home, which no CLI writes a session into.
    pub fn locate_in(spec: &TranscriptSpec, roots: &Roots, cwd: &Path) -> Option<Transcript> {
        Self::locate_since(spec, roots, cwd, None)
    }

    /// [`Transcript::locate_in`] for an agent that started at `since_ms` (epoch
    /// milliseconds): only a session that began then or later is its own.
    ///
    /// A directory holds every conversation anyone had there, a person's own
    /// and an earlier agent's included, so "the newest in this directory" can be
    /// somebody else's. An agent knows when it started, and its session is the
    /// first one begun after that. `None` is the old rule: the newest session.
    pub fn locate_since(
        spec: &TranscriptSpec,
        roots: &Roots,
        cwd: &Path,
        since_ms: Option<u64>,
    ) -> Option<Transcript> {
        let format = spec.format?;
        let location = spec.location.as_deref()?;
        // An agent's own session is the first one begun since it started, and a
        // session begun later cannot have begun earlier: once found it stays the
        // answer while its record is there. A chat pane asks every few seconds,
        // so it is remembered instead of found again by listing, `stat`ing and
        // (for codex) opening every candidate (audit A49).
        let key = since_ms.map(|since| LocateKey {
            format,
            location: location.to_owned(),
            roots: roots.clone(),
            cwd: cwd.to_path_buf(),
            since,
        });
        if let Some(key) = &key
            && let Some(found) = located(key)
        {
            return Some(found);
        }
        let found = Self::find(format, location, roots, cwd, since_ms)?;
        if let Some(key) = key {
            remember_located(key, &found);
        }
        Some(found)
    }

    /// [`Transcript::locate_since`] without the memory: a look on disk.
    fn find(
        format: TranscriptFormat,
        location: &str,
        roots: &Roots,
        cwd: &Path,
        since_ms: Option<u64>,
    ) -> Option<Transcript> {
        match format {
            TranscriptFormat::OpencodeStorage => {
                locate_store(&expand_path(location, roots)?, cwd, since_ms)
            }
            TranscriptFormat::OpencodeSqlite => {
                locate_database(&expand_path(location, roots)?, cwd, since_ms)
            }
            TranscriptFormat::AntigravityJsonl => {
                locate_antigravity(&expand_path(location, roots)?, cwd, since_ms)
            }
            _ => locate_file(format, location, roots, cwd, since_ms),
        }
    }

    /// Whether this session's record is still on disk.
    fn still_there(&self) -> bool {
        match &self.source {
            Source::File(path) | Source::Database { path, .. } => path.is_file(),
            Source::Store { root, .. } => root.is_dir(),
        }
    }

    /// Every session `spec` describes for `cwd` that began at `since_ms` or
    /// later, newest first (by last write). Only the JSONL programs keep one
    /// file a session; the others answer their single [`Transcript::locate_since`].
    pub fn locate_all_since(
        spec: &TranscriptSpec,
        roots: &Roots,
        cwd: &Path,
        since_ms: Option<u64>,
    ) -> Vec<Transcript> {
        let (Some(format), Some(location)) = (spec.format, spec.location.as_deref()) else {
            return Vec::new();
        };
        if format == TranscriptFormat::OpencodeSqlite {
            // Every session created since the request, newest first: a review
            // may have run in more than one, as a JSONL program's can.
            let Some(db) = expand_path(location, roots) else {
                return Vec::new();
            };
            return locate_databases(&db, cwd, since_ms);
        }
        if format == TranscriptFormat::OpencodeStorage {
            return Self::locate_since(spec, roots, cwd, since_ms)
                .into_iter()
                .collect();
        }
        if format == TranscriptFormat::AntigravityJsonl {
            // One conversation a directory is named at a time (agy's own map).
            return Self::locate_since(spec, roots, cwd, since_ms)
                .into_iter()
                .collect();
        }
        let mut files = collect_files(format, location, roots, cwd, since_ms);
        files.sort_by_key(|a| std::cmp::Reverse(a.0));
        files
            .into_iter()
            .filter_map(|(_, path)| {
                let session = path.file_stem()?.to_str()?.to_owned();
                Some(Transcript {
                    format,
                    session,
                    source: Source::File(path),
                })
            })
            .collect()
    }

    /// Read what the record gained since `since`.
    ///
    /// A cursor from another session — a program that started a new one, a task
    /// that was handed off — reads from the beginning, because the bytes it
    /// named are another session's.
    pub fn read(&self, since: &str) -> Result<Page, TranscriptError> {
        let from = self.offset(since);
        match &self.source {
            Source::File(path) => self.read_file(path, from),
            Source::Store { root, session } => self.read_store(root, session, from),
            Source::Database { path, session } => self.read_database(path, session, from),
        }
    }

    /// The newest messages: the last page of the record, read from its end
    /// without parsing what comes before it.
    ///
    /// `cursor` is where [`Transcript::read`] continues from (the end of what was
    /// read), `older` where [`Transcript::read_before`] goes back from.
    pub fn read_tail(&self) -> Result<Page, TranscriptError> {
        self.read_back(None)
    }

    /// The page of messages written just before `before` (an `older` cursor of
    /// this session). A cursor of another session answers the newest page.
    pub fn read_before(&self, before: &str) -> Result<Page, TranscriptError> {
        self.read_back(self.position_of(before))
    }

    /// One page ending at `end` (the record's end when `None`).
    fn read_back(&self, end: Option<usize>) -> Result<Page, TranscriptError> {
        match &self.source {
            Source::File(path) => self.read_file_back(path, end),
            Source::Store { root, session } => {
                let messages = store_messages(root, session)?;
                let total = messages.len();
                let stop = end.map_or(total, |end| end.min(total));
                let start = stop.saturating_sub(MAX_MESSAGES);
                let mut page = Vec::new();
                for (path, id) in &messages[start..stop] {
                    if let Some(message) = store_message(root, id, path) {
                        page.push(message);
                    }
                }
                Ok(self.indexed_page(page, start, stop))
            }
            Source::Database { path, session } => {
                let (start, stop, rows) = database_page(path, session, |total| {
                    let stop = end.map_or(total, |end| end.min(total));
                    (stop.saturating_sub(MAX_MESSAGES), stop)
                })?;
                let page = rows.iter().filter_map(database_message).collect();
                Ok(self.indexed_page(page, start, stop))
            }
        }
    }

    /// A page of an index-addressed store: `[start, stop)`.
    fn indexed_page(&self, messages: Vec<Message>, start: usize, stop: usize) -> Page {
        Page {
            messages,
            cursor: self.cursor(stop),
            more: false,
            older: (start > 0).then(|| self.cursor(start)),
        }
    }

    /// One JSONL record read backwards from `end` (its length when `None`):
    /// whole lines only, in windows that double until a page of messages is held
    /// or the start of the file is reached. Only the windows read are parsed.
    fn read_file_back(&self, path: &Path, end: Option<usize>) -> Result<Page, TranscriptError> {
        let fail = |source: std::io::Error| TranscriptError::Read {
            path: path.to_path_buf(),
            source,
        };
        let mut file = std::fs::File::open(path).map_err(fail)?;
        let len = file.metadata().map_err(fail)?.len();
        let end = end.map_or(len, |end| (end as u64).min(len));
        let mut window = MAX_BYTES as u64;
        loop {
            let start = end.saturating_sub(window);
            file.seek(SeekFrom::Start(start)).map_err(fail)?;
            let mut buffer = vec![0u8; (end - start) as usize];
            file.read_exact(&mut buffer).map_err(fail)?;
            // A window that does not reach the file's start begins mid-line: that
            // partial line is left to the next, wider window.
            let skip = if start > 0 {
                buffer
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .map_or(buffer.len(), |at| at + 1)
            } else {
                0
            };
            let (whole, used) = whole_lines(&buffer[skip..], end >= len);
            let mut lines: Vec<(usize, Message)> = Vec::new();
            let mut delivered = Delivered::default();
            let mut at = start as usize + skip;
            for raw in whole.split_inclusive(|byte| *byte == b'\n') {
                let text = raw.strip_suffix(b"\n").unwrap_or(raw);
                let queued = is_queued_line(self.format, text);
                for message in parse_messages(self.format, text) {
                    if delivered.admit(&message, queued) {
                        lines.push((at, message));
                    }
                }
                at += raw.len();
            }
            if start > 0 && lines.len() < MAX_MESSAGES {
                window = window.saturating_mul(2);
                continue;
            }
            let mut lines = fold_attachments(lines);
            let dropped = lines.len().saturating_sub(MAX_MESSAGES);
            let kept = lines.split_off(dropped);
            let older = match kept.first() {
                // Everything before the first kept message was read and is
                // all of it when the window reached the file's start.
                Some((position, _)) if start > 0 || dropped > 0 => Some(self.cursor(*position)),
                _ => None,
            };
            return Ok(Page {
                messages: kept.into_iter().map(|(_, message)| message).collect(),
                cursor: self.cursor(start as usize + skip + used),
                more: false,
                older,
            });
        }
    }

    /// The question the agent's terminal is waiting on, for a program whose
    /// record says so (Claude Code's question tool). `None` for any other
    /// program and for a record with nothing unanswered.
    pub fn pending_question(&self) -> Result<Option<PendingQuestion>, TranscriptError> {
        let (TranscriptFormat::ClaudeJsonl, Source::File(path)) = (self.format, &self.source)
        else {
            return Ok(None);
        };
        let fail = |source: std::io::Error| TranscriptError::Read {
            path: path.clone(),
            source,
        };
        let mut file = std::fs::File::open(path).map_err(fail)?;
        let meta = file.metadata().map_err(fail)?;
        let len = meta.len();
        // A record that has not grown or been touched since the last look waits on
        // the same question: the tail is read and parsed again only when it moved.
        let stamp = (len, meta.modified().ok());
        static ASKED: Mutex<Vec<Asked>> = Mutex::new(Vec::new());
        if let Ok(asked) = ASKED.lock()
            && let Some((_, _, question)) = asked
                .iter()
                .find(|(seen, at, _)| seen == path && *at == stamp)
        {
            return Ok(question.clone());
        }
        let question = Self::question_in(&mut file, len).map_err(fail)?;
        if let Ok(mut asked) = ASKED.lock() {
            asked.retain(|(seen, _, _)| seen != path);
            asked.push((path.clone(), stamp, question.clone()));
            let over = asked.len().saturating_sub(LOCATED_KEPT);
            asked.drain(..over);
        }
        Ok(question)
    }

    /// The question the last [`MAX_BYTES`] of a Claude record wait on.
    fn question_in(
        file: &mut std::fs::File,
        len: u64,
    ) -> Result<Option<PendingQuestion>, std::io::Error> {
        let start = len.saturating_sub(MAX_BYTES as u64);
        file.seek(SeekFrom::Start(start))?;
        let mut buffer = Vec::with_capacity((len - start) as usize);
        file.read_to_end(&mut buffer)?;
        // A window that starts mid-line leaves that partial line out.
        let skip = if start > 0 {
            buffer
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(buffer.len(), |at| at + 1)
        } else {
            0
        };
        Ok(claude_pending_question(&buffer[skip..]))
    }

    /// Whether `cursor` names a position in this session (not another's, not empty).
    pub fn names(&self, cursor: &str) -> bool {
        self.position_of(cursor).is_some()
    }

    /// The position `since` names in this session, if it names one.
    fn position_of(&self, since: &str) -> Option<usize> {
        let (session, position) = since.rsplit_once('@')?;
        if session != self.session {
            return None;
        }
        position.trim().parse::<usize>().ok()
    }

    /// The position `since` names in this session, or 0 when it names none.
    fn offset(&self, since: &str) -> usize {
        let Some((session, position)) = since.rsplit_once('@') else {
            return 0;
        };
        if session != self.session {
            return 0;
        }
        position.trim().parse::<usize>().unwrap_or(0)
    }

    /// The cursor naming `position` in this session.
    fn cursor(&self, position: usize) -> String {
        format!("{}@{position}", self.session)
    }

    /// One JSONL record: seek to `from`, parse what was appended.
    fn read_file(&self, path: &Path, from: usize) -> Result<Page, TranscriptError> {
        let mut file = std::fs::File::open(path).map_err(|source| TranscriptError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let len = file
            .metadata()
            .map_err(|source| TranscriptError::Read {
                path: path.to_path_buf(),
                source,
            })?
            .len();
        // A file shorter than the cursor was replaced (a new session writing
        // over an old name) or truncated: its offsets mean nothing now.
        let start = if (from as u64) > len { 0 } else { from as u64 };
        file.seek(SeekFrom::Start(start))
            .map_err(|source| TranscriptError::Read {
                path: path.to_path_buf(),
                source,
            })?;
        let mut size = MAX_BYTES;
        // A record longer than one read (a program's request dump can run to
        // megabytes) holds no whole line in the buffer: read wider until a line
        // fits, or the cursor would never pass it and nothing after it shows.
        let (buffer, used) = loop {
            file.seek(SeekFrom::Start(start))
                .map_err(|source| TranscriptError::Read {
                    path: path.to_path_buf(),
                    source,
                })?;
            let mut buffer = Vec::with_capacity(size.min(len as usize));
            let read = (&mut file)
                .take(size as u64)
                .read_to_end(&mut buffer)
                .map_err(|source| TranscriptError::Read {
                    path: path.to_path_buf(),
                    source,
                })?;
            let at_eof = start + read as u64 >= len;
            let (body, _) = whole_lines(&buffer, at_eof);
            if !body.is_empty() || at_eof {
                let used = body.len();
                break (buffer, used);
            }
            size = size.saturating_mul(2);
        };
        let body = &buffer[..used];
        let mut messages = Vec::new();
        let mut delivered = Delivered::default();
        let mut position = start as usize;
        for line in body.split_inclusive(|byte| *byte == b'\n') {
            // A page that fills up stops at a line boundary, so the next read
            // starts at that line rather than in the middle of it.
            if messages.len() >= MAX_MESSAGES {
                break;
            }
            position += line.len();
            let text = line.strip_suffix(b"\n").unwrap_or(line);
            let queued = is_queued_line(self.format, text);
            for message in parse_messages(self.format, text) {
                if delivered.admit(&message, queued) {
                    messages.push((position, message));
                }
            }
        }
        let messages = fold_attachments(messages)
            .into_iter()
            .map(|(_, message)| message)
            .collect();
        let more = position < len as usize;
        Ok(Page {
            messages,
            cursor: self.cursor(position),
            more,
            older: None,
        })
    }

    /// OpenCode's store: the messages after `from`, with their parts.
    fn read_store(&self, root: &Path, session: &str, from: usize) -> Result<Page, TranscriptError> {
        let messages = store_messages(root, session)?;
        let total = messages.len();
        let mut page = Vec::new();
        let mut position = from.min(total);
        while position < total && page.len() < MAX_MESSAGES {
            let (path, id) = &messages[position];
            if let Some(message) = store_message(root, id, path) {
                page.push(message);
            }
            position += 1;
        }
        Ok(Page {
            messages: page,
            cursor: self.cursor(position),
            more: position < total,
            older: None,
        })
    }

    /// OpenCode's database: the session's messages after `from`.
    ///
    /// The cursor is the same message index the store format uses (one
    /// OpenCode's two shapes hold the same rows), so a session that moved from a
    /// folder to the database keeps paging where it was.
    fn read_database(
        &self,
        path: &Path,
        session: &str,
        from: usize,
    ) -> Result<Page, TranscriptError> {
        // The page is read in SQL, `MAX_MESSAGES` rows from `from`, with only
        // those rows' parts: not every message and part of the session.
        let mut total = 0;
        let (start, stop, rows) = database_page(path, session, |all| {
            total = all;
            let start = from.min(all);
            (start, (start + MAX_MESSAGES).min(all))
        })?;
        let page: Vec<Message> = rows.iter().filter_map(database_message).collect();
        debug_assert!(start <= stop);
        Ok(Page {
            messages: page,
            cursor: self.cursor(stop),
            more: stop < total,
            older: None,
        })
    }
}

/// How close, in ms, a queued command and a `user` record of the same words
/// must be to be one message recorded twice.
const DELIVERY_WINDOW_MS: i64 = 30_000;

/// Spots a message the record holds twice: a queued command and a `user` record
/// of the same text, stamped within [`DELIVERY_WINDOW_MS`] of each other. Two
/// records of the same kind are never merged, so a person who sends the same
/// words twice sees both. It sees one read's lines only.
#[derive(Default)]
struct Delivered {
    seen: Vec<(Message, bool)>,
}

impl Delivered {
    /// Whether `message` (from a queued command when `queued`) is new; it is not
    /// when the other kind of record already holds the same words just before.
    fn admit(&mut self, message: &Message, queued: bool) -> bool {
        if message.role != Role::User {
            return true;
        }
        let repeat = self.seen.iter().rev().any(|(earlier, was_queued)| {
            *was_queued != queued
                && earlier.text == message.text
                && matches!((earlier.at_ms, message.at_ms),
                    (Some(a), Some(b)) if (b - a).abs() <= DELIVERY_WINDOW_MS)
        });
        if !repeat {
            self.seen.push((message.clone(), queued));
        }
        !repeat
    }
}

/// Whether a Claude Code line is a queued command's record.
fn is_queued_line(format: TranscriptFormat, line: &[u8]) -> bool {
    format == TranscriptFormat::ClaudeJsonl && line.windows(16).any(|w| w == b"\"queued_command\"")
}

/// The whole lines of `buffer`, and how many bytes they take.
///
/// A half-written last line is not a line: a program appending its record can
/// be caught mid-write, and parsing half a JSON object would either fail or,
/// worse, parse something the agent never said. The exception is a tail that is
/// already a complete value, which is how a record whose very last line has no
/// trailing newline still shows.
fn whole_lines(buffer: &[u8], at_eof: bool) -> (&[u8], usize) {
    let Some(last) = buffer.iter().rposition(|byte| *byte == b'\n') else {
        if at_eof && serde_json::from_slice::<Value>(buffer).is_ok() {
            return (buffer, buffer.len());
        }
        return (&[], 0);
    };
    let tail = &buffer[last + 1..];
    if !tail.is_empty() && at_eof && serde_json::from_slice::<Value>(tail).is_ok() {
        return (buffer, buffer.len());
    }
    (&buffer[..=last], last + 1)
}

/// One JSONL line as a message, or `None` when the line is bookkeeping.
///
/// Malformed lines are bookkeeping too: a record is read as it is written, and
/// one line that does not parse must not blind the rest of the conversation.
#[cfg(test)]
fn parse_line(format: TranscriptFormat, line: &[u8]) -> Option<Message> {
    parse_messages(format, line).into_iter().next()
}

/// One JSONL line as its messages: usually one, two when a user turn mixes
/// shprd's news with words the person typed.
fn parse_messages(format: TranscriptFormat, line: &[u8]) -> Vec<Message> {
    if line.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Vec::new();
    }
    let Ok(value) = serde_json::from_slice::<Value>(line) else {
        return Vec::new();
    };
    let message = match format {
        TranscriptFormat::ClaudeJsonl => claude_message(&value),
        TranscriptFormat::CodexJsonl => codex_message(&value),
        TranscriptFormat::PiJsonl => pi_message(&value),
        TranscriptFormat::AntigravityJsonl => antigravity_message(&value),
        // OpenCode's two shapes are read from files of their own, not lines.
        TranscriptFormat::OpencodeStorage | TranscriptFormat::OpencodeSqlite => None,
    };
    let Some(message) = message else {
        return Vec::new();
    };
    shprd_split(message)
        .into_iter()
        .filter_map(|message| hc_clean(message).and_then(files_of))
        .collect()
}

/// The header shprd's service writes before the files it names to the agent
/// (`attachments::compose`), one spelling for one file and one for several.
const FILE_HEADERS: [&str; 2] = [
    "Attached file (open it with your file tools):",
    "Attached files (open them with your file tools):",
];

/// A person's message with the attachment plumbing taken out: the words, and
/// the files as paths.
///
/// shprd types the words, then a header naming the files, then one path per
/// line. Claude Code rewrites a pasted path into `[Image #N]` and records the
/// path on its own line as `[Image: source: PATH]`. None of that is the
/// person's words: the words stay, the paths become [`Message::attachments`],
/// and a line that names files without their paths is marked
/// [`Message::awaits_files`].
fn files_of(message: Message) -> Option<Message> {
    if message.role != Role::User {
        return Some(message);
    }
    let mut paths: Vec<String> = Vec::new();
    let mut seen_image = false;
    // `[Image: source: PATH]` and `[Image #N]`, wherever they stand in the text.
    let mut words = String::with_capacity(message.text.len());
    let mut rest = message.text.as_str();
    while let Some(at) = rest.find("[Image") {
        let after = &rest[at..];
        let source = after.strip_prefix("[Image: source:").and_then(|tail| {
            let end = tail.find(']')?;
            Some((tail[..end].trim(), at + "[Image: source:".len() + end + 1))
        });
        let numbered = after.strip_prefix("[Image #").and_then(|tail| {
            let digits = tail.chars().take_while(char::is_ascii_digit).count();
            (digits > 0 && tail[digits..].starts_with(']'))
                .then_some(at + "[Image #".len() + digits + 1)
        });
        // Claude's resize note: `[Image: original WxH, displayed at WxH. …]`.
        let resize = after.strip_prefix("[Image: original ").and_then(|tail| {
            let dims = tail
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == 'x')
                .count();
            (tail.starts_with(|c: char| c.is_ascii_digit()) && dims > 0)
                .then(|| tail.find(']'))
                .flatten()
                .map(|end| at + "[Image: original ".len() + end + 1)
        });
        if let Some(end) = resize {
            words.push_str(&rest[..at]);
            rest = &rest[end..];
        } else if let Some((path, end)) = source {
            if !path.is_empty() {
                paths.push(path.to_owned());
            }
            words.push_str(&rest[..at]);
            rest = &rest[end..];
        } else if let Some(end) = numbered {
            seen_image = true;
            words.push_str(&rest[..at]);
            rest = &rest[end..];
        } else {
            words.push_str(&rest[..at + "[Image".len()]);
            rest = &rest[at + "[Image".len()..];
        }
    }
    words.push_str(rest);
    // shprd's header: it starts the text or a line, and everything after it is
    // the file list.
    let mut named = false;
    for header in FILE_HEADERS {
        let found = words
            .match_indices(header)
            .find(|(at, _)| *at == 0 || words[..*at].ends_with('\n'))
            .map(|(at, _)| at);
        if let Some(at) = found {
            named = true;
            let tail = words[at + header.len()..].to_owned();
            words.truncate(at);
            paths.extend(
                tail.lines()
                    .map(str::trim)
                    .filter(|line| line.starts_with('/') || line.contains(":\\"))
                    .map(str::to_owned),
            );
            break;
        }
    }
    let awaits = (named || seen_image) && paths.is_empty();
    let message = Message {
        text: words.trim().to_owned(),
        attachments: paths,
        awaits_files: awaits,
        ..message
    };
    (!message.is_empty()).then_some(message)
}

/// Join the line that names a message's files to the line that records where
/// they are, and drop what is left of a message that never got its files.
///
/// Claude Code writes `[Image: source: PATH]` as a user line of its own after
/// the person's, so without this the one message is two.
fn fold_attachments(items: Vec<(usize, Message)>) -> Vec<(usize, Message)> {
    let mut out: Vec<(usize, Message)> = Vec::with_capacity(items.len());
    for (at, message) in items {
        let files_only = message.role == Role::User
            && message.text.is_empty()
            && !message.attachments.is_empty()
            && !message.awaits_files;
        if files_only
            && let Some((_, last)) = out.last_mut()
            && last.role == Role::User
            && last.awaits_files
        {
            last.attachments.extend(message.attachments);
            last.awaits_files = false;
            continue;
        }
        out.push((at, message));
    }
    out.retain(|(_, message)| !(message.awaits_files && message.text.is_empty()));
    out
}

/// Herdr's own `<hc …>` markup, taken out of a message.
///
/// `hc` tags are for the agent, never for the person: a wrapper
/// `<hc from="t7 name">text</hc>` is another agent's message (shown as a news
/// line with its words), a wrapper without a sender is a notice the host typed
/// (`<hc>t9v exited (signal 1)…</hc>`: hidden, as Shepherdr's chat hides it),
/// and the self-closing tags (`<hc react=…/>`, `suggest`, `no-reply`,
/// `reply-to`) and a task mention's `<hc task=…>…</hc>` block carry no words a
/// person reads. Code, fenced or inline, is left as written. `None` when
/// nothing is left to show.
fn hc_clean(message: Message) -> Option<Message> {
    if !message.text.contains("<hc") {
        return Some(message);
    }
    let trimmed = message.text.trim();
    if message.role == Role::User
        && trimmed.starts_with("<hc")
        && trimmed.ends_with("</hc>")
        && let Some(open_end) = trimmed.find('>')
        && open_end < trimmed.len() - "</hc>".len()
    {
        let open = &trimmed[..open_end];
        let inner = &trimmed[open_end + 1..trimmed.len() - "</hc>".len()];
        if !open.ends_with('/') && !inner.contains("<hc") {
            let words = inner.trim();
            // A sender's wrapper is another agent's words; a wrapper without
            // one is a notice the host typed. Either is shown as a muted line.
            return (!words.is_empty()).then(|| Message {
                role: Role::News,
                text: words.to_owned(),
                ..message
            });
        }
    }
    let text = strip_hc_tags(&message.text);
    let text = text.trim().to_owned();
    let cleaned = Message { text, ..message };
    (!cleaned.is_empty()).then_some(cleaned)
}

/// `text` without its self-closing `<hc …/>` tags and `<hc task=…>…</hc>`
/// blocks, outside code.
fn strip_hc_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, part) in text.split('`').enumerate() {
        if index > 0 {
            out.push('`');
        }
        if index % 2 == 1 {
            out.push_str(part);
            continue;
        }
        let mut rest = part;
        while let Some(at) = rest.find("<hc") {
            let after = &rest[at + 3..];
            let tag = after.starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>');
            let Some(gt) = after.find('>').filter(|_| tag) else {
                out.push_str(&rest[..at + 3]);
                rest = after;
                continue;
            };
            out.push_str(&rest[..at]);
            let open = &after[..gt];
            let mut tail = &after[gt + 1..];
            if !open.ends_with('/') {
                // An opener. A task mention's block and a host notice (no
                // sender) go whole; another agent's wrapper (`from=`) goes and
                // its words stay.
                match tail.find("</hc>") {
                    Some(end) if open.contains("from=") && !open.contains("task=") => {
                        out.push_str(&tail[..end]);
                        tail = &tail[end + "</hc>".len()..];
                    }
                    Some(end) => tail = &tail[end + "</hc>".len()..],
                    None => {}
                }
            }
            rest = tail.strip_prefix('\n').unwrap_or(tail);
        }
        out.push_str(rest);
    }
    out
}

/// The mark the service puts at the start of every line it types into an agent
/// ([`shprd_watch::records::SHPRD_MARK`] is the same words).
const SHPRD_MARK: &str = "[from shprd]";

/// A user turn split into what is shprd's (news lines) and what the person
/// typed.
///
/// A blue bubble is only what the person typed or attached. Whatever the
/// service types into an agent is shprd's: it carries [`SHPRD_MARK`] at the
/// start (news, restart notices, nudges, review kickoffs), or is wrapped in
/// `<shprd-news>` tags, and the program records it as a user turn all the
/// same. The mark is never shown. Words the person typed beside tagged news
/// stay their own message, after the news.
fn shprd_split(message: Message) -> Vec<Message> {
    if message.role != Role::User {
        return vec![message];
    }
    let trimmed = message.text.trim();
    let marked = trimmed.starts_with(SHPRD_MARK);
    if !marked && !trimmed.contains("<shprd-news") {
        return vec![message];
    }
    // The mark opens every line the service types; a turn that queued several
    // carries it more than once.
    let text: String = trimmed
        .lines()
        .map(|line| {
            let line = line.trim_start();
            line.strip_prefix(SHPRD_MARK).map_or(line, str::trim_start)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut lines: Vec<String> = Vec::new();
    let mut rest = String::new();
    let mut remaining = text.as_str();
    while let Some(at) = remaining.find("<shprd-news") {
        rest.push_str(&remaining[..at]);
        let after = &remaining[at..];
        let Some(open_end) = after.find('>') else {
            rest.push_str(after);
            remaining = "";
            break;
        };
        let body = &after[open_end + 1..];
        let (inside, tail) = match body.find("</shprd-news>") {
            Some(end) => (&body[..end], &body[end + "</shprd-news>".len()..]),
            None => (body, ""),
        };
        for line in inside.lines() {
            let line = line.trim();
            if !line.is_empty() {
                lines.push(line.to_owned());
            }
        }
        remaining = tail;
    }
    rest.push_str(remaining);
    // What is left is a paste's wrapper tags and whitespace, or words the
    // person typed beside the news.
    let rest = unwrap_tag(&rest, "pasted_content");
    let rest = rest.trim().to_owned();
    let news = |text: String, from: &Message| Message {
        role: Role::News,
        text,
        tools: Vec::new(),
        at_ms: from.at_ms,
        attachments: Vec::new(),
        awaits_files: false,
    };
    let mut out = Vec::new();
    if marked {
        // The service typed all of it.
        if !rest.is_empty() {
            lines.push(rest);
        }
        if !lines.is_empty() {
            out.push(news(lines.join("\n"), &message));
        }
    } else {
        if !lines.is_empty() {
            out.push(news(lines.join("\n"), &message));
        }
        if !rest.is_empty() {
            out.push(Message {
                text: rest,
                ..message.clone()
            });
        }
    }
    if out.is_empty() { vec![message] } else { out }
}

/// Claude Code: `type: user` and `type: assistant` lines of the main chain.
///
/// A subagent's own conversation is a sidechain (`isSidechain: true`) and is
/// its parent's tool call, not a message the person wrote or read.
fn claude_message(value: &Value) -> Option<Message> {
    if value.get("isSidechain") == Some(&Value::Bool(true))
        || value.get("isApiErrorMessage") == Some(&Value::Bool(true))
    {
        return None;
    }
    let kind = value.get("type")?.as_str()?;
    let at_ms = value
        .get("timestamp")
        .and_then(|at| at.as_str())
        .and_then(iso_ms);
    // A message typed while the agent was mid-turn is not a `user` record: the
    // CLI queues it and records its delivery as a `queued_command` attachment.
    // (The `queue-operation` lines around it are bookkeeping, not read.)
    if kind == "attachment" {
        let attachment = value.get("attachment")?;
        if attachment.get("type")?.as_str()? != "queued_command" {
            return None;
        }
        let prompt = attachment.get("prompt")?.as_str()?;
        let message = Message {
            role: Role::User,
            text: claude_person(prompt.trim())?,
            tools: Vec::new(),
            at_ms,
            attachments: Vec::new(),
            awaits_files: false,
        };
        return (!message.is_empty()).then_some(message);
    }
    let content = value.get("message")?.get("content")?;
    let (role, text, tools) = match kind {
        // A user line is not always the person's: Claude Code writes a slash
        // command, a system reminder and a local command's output there too, so
        // the line has to be cleaned before it is shown as something said.
        "user" => (
            Role::User,
            claude_person(&texts(content, &["text"]))?,
            Vec::new(),
        ),
        "assistant" => {
            let text = texts(content, &["text"]);
            let tools = tool_uses(content, "tool_use", "input");
            (Role::Assistant, text, tools)
        }
        _ => return None,
    };
    let message = Message {
        role,
        text,
        tools,
        at_ms,
        attachments: Vec::new(),
        awaits_files: false,
    };
    (!message.is_empty()).then_some(message)
}

/// Pi: `type: message` lines, whose own `message.role` says who spoke.
fn pi_message(value: &Value) -> Option<Message> {
    if value.get("type")?.as_str()? != "message" {
        return None;
    }
    let message = value.get("message")?;
    let role = match message.get("role")?.as_str()? {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        // A tool's output is its call's result, not a message of its own.
        _ => return None,
    };
    let content = message.get("content")?;
    let text = texts(content, &["text"]);
    let tools = if role == Role::Assistant {
        tool_uses(content, "toolCall", "arguments")
    } else {
        Vec::new()
    };
    let at_ms = message.get("timestamp").and_then(number_ms).or_else(|| {
        value
            .get("timestamp")
            .and_then(|at| at.as_str())
            .and_then(iso_ms)
    });
    let message = Message {
        role,
        text,
        tools,
        at_ms,
        attachments: Vec::new(),
        awaits_files: false,
    };
    (!message.is_empty()).then_some(message)
}

/// Antigravity: one step a line. `USER_INPUT` holds the person's words inside
/// `<USER_REQUEST>` (the rest of the step is agy's own time and setting notes),
/// `PLANNER_RESPONSE` is the model's reply with its `tool_calls`, and every other
/// step (`GENERIC`, a tool's output) is bookkeeping a chat does not show.
fn antigravity_message(value: &Value) -> Option<Message> {
    let at_ms = value
        .get("created_at")
        .and_then(Value::as_str)
        .and_then(iso_ms);
    let content = value.get("content").and_then(Value::as_str).unwrap_or("");
    let message = match value.get("type")?.as_str()? {
        "USER_INPUT" => {
            let text = content
                .split_once("<USER_REQUEST>")
                .map(|(_, rest)| rest.split("</USER_REQUEST>").next().unwrap_or(rest))
                .unwrap_or(content);
            Message {
                role: Role::User,
                text: text.trim().to_owned(),
                tools: Vec::new(),
                at_ms,
                attachments: Vec::new(),
                awaits_files: false,
            }
        }
        "PLANNER_RESPONSE" => {
            let tools = value
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(|calls| {
                    calls
                        .iter()
                        .map(|call| ToolCall {
                            name: call
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_owned(),
                            summary: call
                                .get("args")
                                .map(lowercase_keys)
                                .map(|args| summary_of(&args))
                                .unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            Message {
                role: Role::Assistant,
                text: content.trim().to_owned(),
                tools,
                at_ms,
                attachments: Vec::new(),
                awaits_files: false,
            }
        }
        _ => return None,
    };
    (!message.is_empty()).then_some(message)
}

/// `value` with its object keys lower-cased: agy names a tool's arguments
/// `Path`, `Command`, so [`summary_of`]'s field list must meet them.
fn lowercase_keys(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.to_lowercase(), value.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Codex: `response_item` lines holding a message or a tool call.
///
/// Codex records its own brief as `developer` messages; a person never wrote
/// them and a chat never shows them.
fn codex_message(value: &Value) -> Option<Message> {
    if value.get("type")?.as_str()? != "response_item" {
        return None;
    }
    let payload = value.get("payload")?;
    let at_ms = value
        .get("timestamp")
        .and_then(|at| at.as_str())
        .and_then(iso_ms);
    match payload.get("type")?.as_str()? {
        "message" => {
            let role = match payload.get("role")?.as_str()? {
                "user" => Role::User,
                "assistant" => Role::Assistant,
                _ => return None,
            };
            let content = payload.get("content")?;
            // Codex records its own brief (the AGENTS.md text, the environment)
            // in user-role blocks; a person's turn is the one that is neither.
            let text = match role {
                Role::User => {
                    texts_where(content, &["input_text", "output_text", "text"], |text| {
                        !codex_injected(text)
                    })
                }
                Role::Assistant | Role::News => {
                    texts(content, &["input_text", "output_text", "text"])
                }
            };
            let message = Message {
                role,
                text,
                tools: Vec::new(),
                at_ms,
                attachments: Vec::new(),
                awaits_files: false,
            };
            (!message.is_empty()).then_some(message)
        }
        "function_call" => Some(tool_message(
            payload.get("name")?.as_str()?,
            payload.get("arguments").and_then(json_text).as_deref(),
            at_ms,
        )),
        "custom_tool_call" => Some(tool_message(
            payload.get("name")?.as_str()?,
            payload.get("input").and_then(json_text).as_deref(),
            at_ms,
        )),
        _ => None,
    }
}

/// A tool call on its own, as Codex records one.
fn tool_message(name: &str, arguments: Option<&str>, at_ms: Option<i64>) -> Message {
    let summary = match arguments {
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(value) => summary_of(&value),
            Err(_) => clip(text),
        },
        None => String::new(),
    };
    Message {
        role: Role::Assistant,
        text: String::new(),
        tools: vec![ToolCall {
            name: name.to_owned(),
            summary,
        }],
        at_ms,
        attachments: Vec::new(),
        awaits_files: false,
    }
}

// ---------------------------------------------------------------------------
// What the CLI wrote, and what the person did
// ---------------------------------------------------------------------------

/// Prefixes of the lines Claude Code writes into a user turn that a person
/// never typed.
///
/// Ported from Shepherdr's `INJECTED` (`core/chat-log.js:167`, MIT, `a3f327a`):
/// a slash command's wrapper, a system reminder, a background task's notice, a
/// local command's output and its caveat, and the "[Request interrupted" line.
/// Every real Claude session carries these, so a chat that showed them would
/// put the CLI's own bookkeeping in the person's mouth from the first open.
const CLAUDE_INJECTED: [&str; 9] = [
    "<local-command-",
    "<system-reminder",
    "<bash-",
    "<task-notification",
    "<user-memory-input",
    "<user-prompt-submit-hook",
    "<command-message",
    "Caveat: The messages below",
    "[Request interrupted",
];

/// Prefixes of the blocks Codex writes into a user turn for the program itself.
///
/// Ported from Shepherdr's `CODEX_INJECTED` (`core/chat-log.js:168`): the
/// repository's instructions, the environment, a shell command it ran, and the
/// markers of a turn or an agent it started.
const CODEX_INJECTED: [&str; 8] = [
    "# AGENTS.md instructions",
    "<environment_context",
    "<user_instructions",
    "<user_shell_command",
    "<turn_aborted",
    "<subagent_notification",
    "<skill",
    "<INSTRUCTIONS",
];

/// Whether a Claude Code user line is the CLI's own text rather than the
/// person's.
fn claude_injected(text: &str) -> bool {
    let text = text.trim_start();
    CLAUDE_INJECTED
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

/// Whether one of Codex's user-role blocks is the program's own text.
fn codex_injected(text: &str) -> bool {
    let text = text.trim_start();
    CODEX_INJECTED.iter().any(|prefix| text.starts_with(prefix))
}

/// The person's words out of a Claude Code user line, or `None` when the line
/// holds none.
///
/// A slash command is the one wrapped line that *is* the person's: the CLI
/// records `/login` as `<command-name>`/`<command-args>`, so it comes back as
/// the command they typed. Everything else is filtered, and the wrappers Claude
/// puts around a person's own words — a system reminder in the middle, a
/// `<pasted_content>` around a paste — are removed rather than shown.
fn claude_person(text: &str) -> Option<String> {
    if let Some(name) = tagged(text, "command-name") {
        let args = tagged(text, "command-args").unwrap_or_default();
        let line = format!("{} {}", name.trim(), args.trim()).trim().to_owned();
        return (!line.is_empty()).then_some(line);
    }
    if claude_injected(text) {
        return None;
    }
    // A system reminder's *body* is the CLI's too, so it goes with its tags; a
    // paste's tags are the CLI's wrapper around the person's own words, so only
    // the tags go.
    let cleaned = unwrap_tag(&strip_tag(text, "system-reminder"), "pasted_content");
    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

/// The text between `<name>` and `</name>`, when both are on the line.
fn tagged(text: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(text[start..end].to_owned())
}

/// `text` with every `<name …>…</name>` block taken out.
///
/// The opening tag may carry attributes (`<pasted_content id="6fd4">`), which is
/// how the CLI wraps what a person pasted.
fn strip_tag(text: &str, name: &str) -> String {
    let open = format!("<{name}");
    let close = format!("</{name}");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(&open) {
        out.push_str(&rest[..at]);
        let after = &rest[at..];
        let Some(gt) = after.find('>') else {
            out.push_str(after);
            return out;
        };
        let body = &after[gt + 1..];
        let Some(end) = body.find(&close) else {
            out.push_str(after);
            return out;
        };
        let tail = &body[end..];
        let Some(tail_gt) = tail.find('>') else {
            out.push_str(after);
            return out;
        };
        rest = &tail[tail_gt + 1..];
    }
    out.push_str(rest);
    out
}

/// `text` with the `<name …>` and `</name>` tags taken off and what they
/// wrapped kept, which is how the CLI's wrapper around a paste is removed
/// without removing the paste.
fn unwrap_tag(text: &str, name: &str) -> String {
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix(close.as_str()) {
            rest = after;
            continue;
        }
        // A closing tag that carries attributes (`</pasted_content id="56ab">`)
        // or has its slash escaped (`<\/pasted_content …>`) is the same wrapper
        // as the pasted block shows it.
        let closing = format!("</{name}");
        let escaped = format!("<\\/{name}");
        if let Some(after) = rest
            .strip_prefix(closing.as_str())
            .or_else(|| rest.strip_prefix(escaped.as_str()))
        {
            match after.find('>') {
                Some(gt) => {
                    rest = &after[gt + 1..];
                    continue;
                }
                None => break,
            }
        }
        if let Some(after) = rest.strip_prefix(open.as_str()) {
            match after.find('>') {
                Some(gt) => {
                    rest = &after[gt + 1..];
                    continue;
                }
                None => break,
            }
        }
        // Copy up to the next '<', which is where a tag could start.
        let next = rest
            .char_indices()
            .skip(1)
            .find(|(_, ch)| *ch == '<')
            .map_or(rest.len(), |(at, _)| at);
        out.push_str(&rest[..next]);
        rest = &rest[next..];
    }
    out
}

/// The text of a message's content, which a program writes as a string or as a
/// list of typed blocks.
///
/// `kinds` names the block types this program uses for a person's or an agent's
/// words; every other block (thinking, a tool's result, an image) is not text a
/// chat row shows.
fn texts(content: &Value, kinds: &[&str]) -> String {
    texts_where(content, kinds, |_| true)
}

/// [`texts`], keeping only the blocks `keep` accepts.
fn texts_where(content: &Value, kinds: &[&str], keep: impl Fn(&str) -> bool) -> String {
    match content {
        Value::String(text) => {
            let text = text.trim();
            if keep(text) {
                text.to_owned()
            } else {
                String::new()
            }
        }
        Value::Array(blocks) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter(|block| {
                    block
                        .get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|kind| kinds.contains(&kind))
                })
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .map(str::trim)
                .filter(|text| !text.is_empty() && keep(text))
                .collect();
            parts.join("\n\n")
        }
        _ => String::new(),
    }
}

/// The tool calls of one reply, from the blocks of `kind`.
fn tool_uses(content: &Value, kind: &str, arguments: &str) -> Vec<ToolCall> {
    let Value::Array(blocks) = content else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some(kind))
        .map(|block| ToolCall {
            name: block
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_owned(),
            summary: block.get(arguments).map(summary_of).unwrap_or_default(),
        })
        .collect()
}

/// One line about a tool call: the field a person would want first, else the
/// call's own words cut short.
fn summary_of(value: &Value) -> String {
    const FIELDS: [&str; 10] = [
        "command",
        "file_path",
        "path",
        "pattern",
        "description",
        "query",
        "url",
        "prompt",
        "input",
        "text",
    ];
    if let Value::Object(fields) = value {
        for field in FIELDS {
            if let Some(found) = fields.get(field).and_then(Value::as_str)
                && !found.trim().is_empty()
            {
                return clip(found);
            }
        }
    }
    match value {
        Value::String(text) => clip(text),
        other => clip(&other.to_string()),
    }
}

/// `text`'s first line, cut to a length a row can show.
fn clip(text: &str) -> String {
    const LIMIT: usize = 120;
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() <= LIMIT {
        return line.to_owned();
    }
    let kept: String = line.chars().take(LIMIT).collect();
    format!("{kept}…")
}

/// A JSON value as text, for a field that a program sometimes writes as a
/// string and sometimes as an object.
fn json_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

/// A millisecond timestamp, whichever of the two shapes a program writes.
fn number_ms(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|ms| ms as i64))
        .or_else(|| value.as_str().and_then(iso_ms))
}

/// An RFC 3339 timestamp as ms since the epoch.
fn iso_ms(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.timestamp_millis())
}

// ---------------------------------------------------------------------------
// Finding the session
// ---------------------------------------------------------------------------

/// A record's question as last parsed: the file, its length and mtime then, and
/// the question it waited on.
type Asked = (PathBuf, (u64, Option<SystemTime>), Option<PendingQuestion>);

/// What a located session is remembered under: everything the search read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LocateKey {
    format: TranscriptFormat,
    location: String,
    roots: Roots,
    cwd: PathBuf,
    since: u64,
}

/// How many located sessions (and pending questions) are remembered.
const LOCATED_KEPT: usize = 64;

/// The sessions found for an agent that knows when it started, newest last.
static LOCATED: Mutex<Vec<(LocateKey, Transcript)>> = Mutex::new(Vec::new());

/// The session remembered for `key`, while its record is still there.
fn located(key: &LocateKey) -> Option<Transcript> {
    let found = LOCATED
        .lock()
        .ok()?
        .iter()
        .find(|(kept, _)| kept == key)
        .map(|(_, found)| found.clone())?;
    if found.still_there() {
        return Some(found);
    }
    if let Ok(mut kept) = LOCATED.lock() {
        kept.retain(|(kept, _)| kept != key);
    }
    None
}

/// Remembers `found` as `key`'s session.
fn remember_located(key: LocateKey, found: &Transcript) {
    if let Ok(mut kept) = LOCATED.lock() {
        kept.retain(|(kept, _)| *kept != key);
        kept.push((key, found.clone()));
        let over = kept.len().saturating_sub(LOCATED_KEPT);
        kept.drain(..over);
    }
}

/// Every file a pattern names that began at `since_ms` or later, as
/// `(last write, path)`, in no order.
fn collect_files(
    format: TranscriptFormat,
    location: &str,
    roots: &Roots,
    cwd: &Path,
    since_ms: Option<u64>,
) -> Vec<(SystemTime, PathBuf)> {
    let mut out = Vec::new();
    let Some((root, components)) = pattern_parts(location, roots, cwd, format) else {
        return out;
    };
    let since = since_ms.map(|ms| {
        std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms.saturating_sub(1_000))
    });
    // Times first, the cheap part; a codex rollout is opened (once, then
    // remembered) only when its times qualify (audit A49).
    let here = (format == TranscriptFormat::CodexJsonl).then(|| Here::of(cwd));
    walk(&root, &components, 0, &mut |path| {
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        let Ok(modified) = meta.modified() else {
            return;
        };
        let began = meta.created().unwrap_or(modified);
        if since.is_some_and(|since| began < since) {
            return;
        }
        if here.as_ref().is_some_and(|here| !codex_belongs(path, here)) {
            return;
        }
        out.push((modified, path.to_path_buf()));
    });
    out
}

/// The newest file a pattern names, for the JSONL programs.
///
/// Every candidate is judged by its times first, the cheap part, and only then,
/// best first, asked which directory it belongs to: a codex rollout is opened
/// only until the first one of `cwd`'s is found, not all of them on every look
/// (audit A49), and what a rollout says is remembered.
fn locate_file(
    format: TranscriptFormat,
    location: &str,
    roots: &Roots,
    cwd: &Path,
    since_ms: Option<u64>,
) -> Option<Transcript> {
    let (root, components) = pattern_parts(location, roots, cwd, format)?;
    // A second of slack: a clock the host and the file system read apart.
    let since = since_ms.map(|ms| {
        std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms.saturating_sub(1_000))
    });
    let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
    walk(&root, &components, 0, &mut |path| {
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        let Ok(modified) = meta.modified() else {
            return;
        };
        match since {
            // The first session begun since the agent started is its own.
            Some(since) => {
                let began = meta.created().unwrap_or(modified);
                if began >= since {
                    candidates.push((began, path.to_path_buf()));
                }
            }
            None => candidates.push((modified, path.to_path_buf())),
        }
    });
    // Best first: the earliest begun since the start, or the newest touched. A
    // tie keeps the order the search met them in, as it always did: the first for
    // the earliest, the last for the newest.
    if since.is_some() {
        candidates.sort_by_key(|(at, _)| *at);
    } else {
        candidates.reverse();
        candidates.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    }
    let here = (format == TranscriptFormat::CodexJsonl).then(|| Here::of(cwd));
    let path = candidates
        .into_iter()
        .map(|(_, path)| path)
        .find(|path| here.as_ref().is_none_or(|here| codex_belongs(path, here)))?;
    let session = path.file_stem()?.to_str()?.to_owned();
    Some(Transcript {
        format,
        session,
        source: Source::File(path),
    })
}

/// The record file of the newest Antigravity conversation of `cwd`, under agy's
/// own folder `root` (`~/.gemini/antigravity-cli`), when there is one.
pub fn antigravity_record(root: &Path, cwd: &Path) -> Option<PathBuf> {
    match locate_antigravity(root, cwd, None)?.source {
        Source::File(path) => Some(path),
        Source::Store { .. } | Source::Database { .. } => None,
    }
}

/// The newest Antigravity conversation of `cwd`.
///
/// `root` is agy's `~/.gemini/antigravity-cli`. Its `cache/last_conversations.json`
/// maps each working directory to the id of the conversation last run there; the
/// record is that conversation's `brain/<id>/.system_generated/logs/transcript.jsonl`.
/// The directory is compared as written and as resolved, so a `/tmp` worktree
/// meets agy's `/private/tmp` entry. With `since_ms`, a conversation whose record
/// began before it is somebody else's.
fn locate_antigravity(root: &Path, cwd: &Path, since_ms: Option<u64>) -> Option<Transcript> {
    let map: Value =
        serde_json::from_slice(&std::fs::read(root.join("cache/last_conversations.json")).ok()?)
            .ok()?;
    let map = map.as_object()?;
    let resolved = std::fs::canonicalize(cwd).ok();
    let id = map
        .get(cwd.to_str()?)
        .or_else(|| map.get(resolved.as_deref()?.to_str()?))
        .or_else(|| {
            map.iter()
                .find(|(dir, _)| {
                    std::fs::canonicalize(dir)
                        .ok()
                        .is_some_and(|real| Some(&real) == resolved.as_ref())
                })
                .map(|(_, id)| id)
        })?
        .as_str()?
        .to_owned();
    let path = root
        .join("brain")
        .join(&id)
        .join(".system_generated/logs/transcript.jsonl");
    let meta = std::fs::metadata(&path).ok()?;
    if let Some(ms) = since_ms {
        let since =
            std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms.saturating_sub(1_000));
        let modified = meta.modified().ok()?;
        if meta.created().unwrap_or(modified) < since {
            return None;
        }
    }
    Some(Transcript {
        format: TranscriptFormat::AntigravityJsonl,
        session: id,
        source: Source::File(path),
    })
}

/// The newest OpenCode session whose own `directory` is `cwd`.
///
/// OpenCode stores one folder a project and one file a session, so the session
/// that belongs to a directory is the one that says so, not the newest one on
/// the machine. The comparison follows symlinks: a session recorded from the
/// resolved path belongs to the directory a person names by its symlinked one.
fn locate_store(root: &Path, cwd: &Path, since_ms: Option<u64>) -> Option<Transcript> {
    let sessions = root.join("session");
    let mut candidates: Vec<(i64, String, PathBuf)> = Vec::new();
    for project in std::fs::read_dir(&sessions).ok()?.flatten() {
        let Ok(files) = std::fs::read_dir(project.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(id) = value.get("id").and_then(Value::as_str) else {
                continue;
            };
            // A session that records no directory at all is not refused: an
            // older OpenCode writes the folder only into the message parts, and
            // an empty `directory` records nothing either.
            let directory = value.get("directory").and_then(Value::as_str);
            if directory.is_some_and(|directory| {
                !directory.is_empty() && !same_dir(Path::new(directory), cwd)
            }) {
                continue;
            }
            let updated = value
                .get("time")
                .and_then(|time| time.get("updated"))
                .and_then(number_ms)
                .unwrap_or(0);
            // An agent's own session began after it started: it is judged by
            // when it was created, never by when it was last touched.
            let created = value
                .get("time")
                .and_then(|time| time.get("created"))
                .and_then(number_ms)
                .unwrap_or(updated);
            if since_ms.is_some_and(|since| created < i64::try_from(since).unwrap_or(i64::MAX)) {
                continue;
            }
            candidates.push((
                if since_ms.is_some() { created } else { updated },
                id.to_owned(),
                path,
            ));
        }
    }
    candidates.sort_by_key(|candidate| candidate.0);
    // The newest session, or (for an agent that knows when it started) the
    // first one begun since.
    let (_, session, _) = if since_ms.is_some() {
        candidates.into_iter().next()?
    } else {
        candidates.pop()?
    };
    Some(Transcript {
        format: TranscriptFormat::OpencodeStorage,
        source: Source::Store {
            root: root.to_path_buf(),
            session: session.clone(),
        },
        session,
    })
}

/// A directory as given and as resolved, resolved once per search.
struct Here {
    given: PathBuf,
    resolved: Option<PathBuf>,
}

impl Here {
    fn of(cwd: &Path) -> Here {
        Here {
            given: cwd.to_path_buf(),
            resolved: cwd.canonicalize().ok(),
        }
    }

    /// Whether `dir` (as recorded, and as it resolved) is this directory.
    fn is(&self, dir: &(PathBuf, Option<PathBuf>)) -> bool {
        let (recorded, resolved) = dir;
        *recorded == self.given
            || (resolved.is_some() && *resolved == self.resolved)
            || self.resolved.as_ref() == Some(recorded)
    }
}

/// The directory each codex rollout records on its first line, as written and as
/// resolved: a rollout's first line never changes, so it is read once a file.
static ROLLOUT_DIRS: Mutex<Option<HashMap<PathBuf, Option<RolloutDir>>>> = Mutex::new(None);

/// A directory as a rollout recorded it, and as it resolves on this machine.
type RolloutDir = (PathBuf, Option<PathBuf>);

/// How many rollouts' directories are remembered before the memory starts over.
const ROLLOUTS_KEPT: usize = 4096;

/// Whether a codex rollout's first line names `here`.
fn codex_belongs(path: &Path, here: &Here) -> bool {
    let remembered = ROLLOUT_DIRS
        .lock()
        .ok()
        .and_then(|dirs| dirs.as_ref().and_then(|dirs| dirs.get(path).cloned()));
    let dir = match remembered {
        Some(dir) => dir,
        None => {
            let dir = rollout_dir(path);
            if let Ok(mut dirs) = ROLLOUT_DIRS.lock() {
                let dirs = dirs.get_or_insert_with(HashMap::new);
                if dirs.len() >= ROLLOUTS_KEPT {
                    dirs.clear();
                }
                // A file that could not be read yet (being written) is asked again.
                if dir.is_some() {
                    dirs.insert(path.to_path_buf(), dir.clone());
                }
            }
            dir
        }
    };
    dir.is_some_and(|dir| here.is(&dir))
}

/// The directory a codex rollout's first line names, as written and as resolved.
pub(crate) fn rollout_dir(path: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    let file = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(file), &mut line).ok()?;
    let value = serde_json::from_str::<Value>(&line).ok()?;
    let recorded = PathBuf::from(value.get("payload")?.get("cwd")?.as_str()?);
    let resolved = recorded.canonicalize().ok();
    Some((recorded, resolved))
}

/// Whether two paths name the same directory.
///
/// A record names the directory its program saw, which on macOS is the resolved
/// form (`/private/var/…`) while a person's command line may hold the symlinked
/// one (`/tmp/…`), so equality of the text is not enough: both are resolved when
/// they are on disk and compared again.
fn same_dir(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// OpenCode's message files for one session, oldest first, as `(path, id)`.
fn store_messages(root: &Path, session: &str) -> Result<Vec<(PathBuf, String)>, TranscriptError> {
    let dir = root.join("message").join(session);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        // A session with no messages yet is not a failure: it is a session
        // that has just started.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(TranscriptError::List { path: dir, source }),
    };
    let mut found: Vec<(i64, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(id) = value.get("id").and_then(Value::as_str) else {
            continue;
        };
        let created = value
            .get("time")
            .and_then(|time| time.get("created"))
            .and_then(number_ms)
            .unwrap_or(0);
        found.push((created, id.to_owned(), path));
    }
    // The id breaks a tie, so two messages created in the same millisecond keep
    // the order the program wrote them in.
    found.sort_by(|left, right| (left.0, &left.1).cmp(&(right.0, &right.1)));
    Ok(found.into_iter().map(|(_, id, path)| (path, id)).collect())
}

/// One OpenCode part, folded into the message it belongs to.
///
/// The two shapes of OpenCode's store hold the same part objects — the folder
/// has one JSON file a part, the database a `data` column a part — so both read
/// them through this one function, and a program that moved its store cannot
/// start showing different words.
fn apply_part(value: &Value, texts: &mut Vec<String>, tools: &mut Vec<ToolCall>) {
    match value.get("type").and_then(Value::as_str) {
        Some("text") => {
            if let Some(text) = value.get("text").and_then(Value::as_str)
                && !text.trim().is_empty()
            {
                texts.push(text.trim().to_owned());
            }
        }
        Some("tool") => {
            let name = value
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_owned();
            let summary = value
                .get("state")
                .and_then(|state| state.get("input"))
                .map(summary_of)
                .unwrap_or_default();
            tools.push(ToolCall { name, summary });
        }
        // Reasoning, step markers, patches and snapshots are bookkeeping.
        _ => {}
    }
}

/// One OpenCode message header and its parts, folded into a message.
///
/// The header is the object the folder store keeps in `message/<id>.json` and
/// the database keeps in `message.data`; the parts are the objects the folder
/// store keeps in `part/<id>/` and the database keeps in `part.data`.
fn fold_opencode(header: &Value, parts: &[Value]) -> Option<Message> {
    let role = match header.get("role").and_then(Value::as_str)? {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        _ => return None,
    };
    let at_ms = header
        .get("time")
        .and_then(|time| time.get("created"))
        .and_then(number_ms);
    let mut texts = Vec::new();
    let mut tools = Vec::new();
    for part in parts {
        apply_part(part, &mut texts, &mut tools);
    }
    // A turn the provider refused (a rejected login, a spent quota) writes no
    // part at all, only `error` on the header: its words are the turn's last
    // word, so a reader sees why the agent stopped instead of nothing.
    if texts.is_empty()
        && tools.is_empty()
        && let Some(error) = opencode_error(header)
    {
        texts.push(error);
    }
    let message = Message {
        role,
        text: texts.join("\n\n"),
        tools,
        at_ms,
        attachments: Vec::new(),
        awaits_files: false,
    };
    (!message.is_empty()).then_some(message)
}

/// The words of the error an OpenCode (or Kilo) message header ended on:
/// `error.data.message`, else the error's name.
fn opencode_error(header: &Value) -> Option<String> {
    let error = header.get("error")?;
    let text = error
        .get("data")
        .and_then(|data| data.get("message"))
        .and_then(Value::as_str)
        .or_else(|| error.get("name").and_then(Value::as_str))?
        .trim();
    (!text.is_empty()).then(|| format!("error: {text}"))
}

/// One OpenCode message, joined with the parts of which it is made.
fn store_message(root: &Path, id: &str, path: &Path) -> Option<Message> {
    let header = std::fs::read_to_string(path).ok()?;
    let header: Value = serde_json::from_str(&header).ok()?;
    let parts = root.join("part").join(id);
    let mut values = Vec::new();
    for part in std::fs::read_dir(&parts).ok()?.flatten() {
        let path = part.path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(value) = serde_json::from_str::<Value>(&text) {
            values.push(value);
        }
    }
    fold_opencode(&header, &values)
}

/// The newest OpenCode session in `db` whose own `directory` is `cwd`.
///
/// OpenCode 1.18.35 writes the same `session`/`message`/`part` tables into a
/// SQLite file rather than a folder of JSON files, and its `session` row names
/// the directory the session belongs to. The database is opened read-only
/// through a `mode=ro` URI, exactly as the watchdog reads it: a chat must never
/// be the reason a live CLI's store is locked or migrated.
fn locate_database(db: &Path, cwd: &Path, since_ms: Option<u64>) -> Option<Transcript> {
    let mut found = database_sessions(db, cwd, since_ms)?;
    // With a floor the first created is the agent's own; without, the newest.
    if since_ms.is_some() {
        found.sort_by_key(|(id, _, _, created)| (*created, id.clone()));
    }
    let (session, ..) = found.into_iter().next()?;
    Some(database_transcript(db, session))
}

/// Every session of `db` that belongs to `cwd` and was created at `since_ms` or
/// later, newest-created first.
fn locate_databases(db: &Path, cwd: &Path, since_ms: Option<u64>) -> Vec<Transcript> {
    let mut found = database_sessions(db, cwd, since_ms).unwrap_or_default();
    found.sort_by_key(|(id, _, _, created)| std::cmp::Reverse((*created, id.clone())));
    found
        .into_iter()
        .map(|(session, ..)| database_transcript(db, session))
        .collect()
}

/// A database session as a transcript.
fn database_transcript(db: &Path, session: String) -> Transcript {
    Transcript {
        format: TranscriptFormat::OpencodeSqlite,
        source: Source::Database {
            path: db.to_path_buf(),
            session: session.clone(),
        },
        session,
    }
}

/// The `session` rows of `db` that belong to `cwd` and began since the floor,
/// in the query's newest-updated-first order.
fn database_sessions(db: &Path, cwd: &Path, since_ms: Option<u64>) -> Option<Vec<SessionRow>> {
    let connection = open_ro(db)?;
    let rows = session_rows(&connection, true).or_else(|| session_rows(&connection, false))?;
    let floor = since_ms.and_then(|since| i64::try_from(since).ok());
    Some(
        rows.into_iter()
            .filter(|(_, _, _, created)| {
                floor.is_none_or(|floor| created.is_some_and(|created| created >= floor))
            })
            .filter(|(_, directory, _, _)| {
                // A session that records no directory at all is not refused: an
                // older OpenCode wrote the folder only into the message parts,
                // and a row with an empty `directory` records nothing either.
                directory.as_deref().is_none_or(|directory| {
                    directory.is_empty() || same_dir(Path::new(directory), cwd)
                })
            })
            .collect(),
    )
}

/// One `session` row: its id, directory, last update and (where the schema has
/// it) creation time.
type SessionRow = (String, Option<String>, Option<i64>, Option<i64>);

/// The `session` rows, newest-updated first. A schema with no `time_created`
/// column (an older OpenCode) is read with the creation time unknown.
fn session_rows(connection: &rusqlite::Connection, with_created: bool) -> Option<Vec<SessionRow>> {
    let sql = if with_created {
        "SELECT id, directory, time_updated, time_created FROM session \
         ORDER BY time_updated DESC, id DESC"
    } else {
        "SELECT id, directory, time_updated, NULL FROM session \
         ORDER BY time_updated DESC, id DESC"
    };
    let mut statement = connection.prepare(sql).ok()?;
    let rows = statement
        .query_map((), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ))
        })
        .ok()?;
    Some(rows.flatten().collect())
}

/// One message row of OpenCode's database, with its parts, oldest first.
struct DatabaseMessage {
    /// The message header, as the folder store keeps it in a file.
    header: Value,
    /// The parts of which the message is made.
    parts: Vec<Value>,
}

/// One page of `session`'s messages, oldest first, with their parts: `range`
/// turns the session's message count into the `[start, stop)` wanted, and the
/// answer is that range and its rows. Only those rows and their parts are read.
fn database_page(
    db: &Path,
    session: &str,
    range: impl FnOnce(usize) -> (usize, usize),
) -> Result<(usize, usize, Vec<DatabaseMessage>), TranscriptError> {
    let list = |path: &Path, source: rusqlite::Error| TranscriptError::List {
        path: path.to_path_buf(),
        source: std::io::Error::other(source),
    };
    let connection = open_ro(db).ok_or_else(|| TranscriptError::List {
        path: db.to_path_buf(),
        source: std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the database could not be opened for reading",
        ),
    })?;
    let total: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM message WHERE session_id = ?1",
            (session,),
            |row| row.get(0),
        )
        .map_err(|error| list(db, error))?;
    let (start, stop) = range(usize::try_from(total).unwrap_or(0));
    let stop = stop.max(start);
    let limit = i64::try_from(stop - start).unwrap_or(i64::MAX);
    let offset = i64::try_from(start).unwrap_or(i64::MAX);
    if limit == 0 {
        return Ok((start, stop, Vec::new()));
    }
    // The page's rows, in the order the program wrote them; the id breaks a tie,
    // exactly as the folder store's own ordering does.
    const PAGE: &str = "SELECT id, time_created, data FROM message WHERE session_id = ?1 \
                        ORDER BY time_created, id LIMIT ?2 OFFSET ?3";
    let mut statement = connection.prepare(PAGE).map_err(|error| list(db, error))?;
    let rows = statement
        .query_map((session, limit, offset), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|error| list(db, error))?;
    let mut headers = Vec::new();
    for row in rows {
        headers.push(row.map_err(|error| list(db, error))?);
    }
    // A database that predates the `part` table has no parts, not an error: its
    // messages still show, with the words the row itself carries.
    let mut parts: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    if let Ok(mut statement) = connection.prepare(&format!(
        "SELECT message_id, data FROM part WHERE session_id = ?1 \
         AND message_id IN (SELECT id FROM ({PAGE})) ORDER BY time_created, id"
    )) {
        let rows = statement
            .query_map((session, limit, offset), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| list(db, error))?;
        for row in rows {
            let (message_id, data) = row.map_err(|error| list(db, error))?;
            if let Ok(value) = serde_json::from_str::<Value>(&data) {
                parts.entry(message_id).or_default().push(value);
            }
        }
    }
    let messages = headers
        .into_iter()
        .filter_map(|(id, _, data)| {
            let header = serde_json::from_str::<Value>(&data).ok()?;
            let parts = parts.remove(&id).unwrap_or_default();
            Some(DatabaseMessage { header, parts })
        })
        .collect();
    Ok((start, stop, messages))
}

/// One database message as the chat shows it.
fn database_message(row: &DatabaseMessage) -> Option<Message> {
    fold_opencode(&row.header, &row.parts)
}

/// Open a SQLite database for reading only.
///
/// The `mode=ro` URI is the whole point: a chat is a reader of a file another
/// process owns, and opening it any other way could lock a live CLI's store or
/// create one that was never there.
fn open_ro(path: &Path) -> Option<rusqlite::Connection> {
    use rusqlite::OpenFlags;
    // `%`, `?` and `#` would end or garble the URI: escape them.
    let escaped = path
        .display()
        .to_string()
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    let uri = format!("file:{escaped}?mode=ro");
    rusqlite::Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .ok()
}

// ---------------------------------------------------------------------------
// The location pattern
// ---------------------------------------------------------------------------

/// The directories a `[transcript]` location may name, resolved by the caller.
///
/// A transcript is written by the agent CLI itself, so the roots are the ones
/// *that* process had: the home it inherits (which shprd never rewrites —
/// `HOME` is a protected variable, [`crate::env`]) and the XDG data home it
/// resolves (`$XDG_DATA_HOME`, else `<home>/.local/share`). Neither is the
/// engine's own home (`SHPRD_HOME`), which a CLI never writes a session under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roots {
    /// The home directory the CLI ran with, which `~` names.
    pub home: PathBuf,
    /// The data home it wrote under, which `{data_home}` names.
    pub data_home: PathBuf,
    /// Claude's `CLAUDE_CONFIG_DIR`, when the CLI ran with one: where its
    /// `projects/` folder lives instead of `<home>/.claude`.
    pub claude_config: Option<PathBuf>,
    /// Codex's `CODEX_HOME`, when the CLI ran with one: where its `sessions/`
    /// folder lives instead of `<home>/.codex`.
    pub codex_home: Option<PathBuf>,
}

impl Roots {
    /// The roots for `home`, with the XDG data rule applied: `data_home` wins
    /// when it is set and not empty, else `<home>/.local/share`.
    pub fn new(home: &Path, data_home: Option<&Path>) -> Roots {
        Roots {
            home: home.to_path_buf(),
            data_home: match data_home.filter(|dir| !dir.as_os_str().is_empty()) {
                Some(dir) => dir.to_path_buf(),
                None => home.join(".local").join("share"),
            },
            claude_config: None,
            codex_home: None,
        }
    }

    /// These roots with Claude's and Codex's own directory variables read off
    /// `base`, an environment map (empty values are unset).
    pub fn with_cli_dirs(mut self, base: &std::collections::BTreeMap<String, String>) -> Roots {
        let read = |name: &str| {
            base.get(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        self.claude_config = read("CLAUDE_CONFIG_DIR");
        self.codex_home = read("CODEX_HOME");
        self
    }

    /// Where Claude keeps its `projects/` folder's parent: `CLAUDE_CONFIG_DIR`,
    /// else `<home>/.claude`.
    pub fn claude_dir(&self) -> PathBuf {
        self.claude_config
            .clone()
            .unwrap_or_else(|| self.home.join(".claude"))
    }

    /// Where Codex keeps its `sessions/` folder's parent: `CODEX_HOME`, else
    /// `<home>/.codex`.
    pub fn codex_dir(&self) -> PathBuf {
        self.codex_home
            .clone()
            .unwrap_or_else(|| self.home.join(".codex"))
    }

    /// The roots for a machine with no `$XDG_DATA_HOME` of its own.
    pub fn at(home: &Path) -> Roots {
        Roots::new(home, None)
    }

    /// The roots of the environment an agent CLI is launched with.
    ///
    /// It is exactly what the CLI itself will resolve: its `HOME`
    /// ([`crate::env::LaunchEnv`] never rewrites it, so it is the inherited one)
    /// and its `$XDG_DATA_HOME` when the base environment carries one. A launch
    /// that rewrote `HOME` in a later milestone would then move the reader with
    /// it, which is what keeps this a fact about the CLI rather than about
    /// shprd: a client that has no such variable answers `None`, and the caller
    /// passes the home it resolved instead.
    pub fn for_launch(base: &std::collections::BTreeMap<String, String>) -> Roots {
        let home = base
            .get("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let data_home = base
            .get("XDG_DATA_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        match home {
            Some(home) => Roots::new(&home, data_home.as_deref()).with_cli_dirs(base),
            // No `HOME` in the base environment at all is a launch nothing can
            // read a record from; `""` makes every lookup miss rather than
            // reaching some other directory.
            None => Roots {
                home: PathBuf::new(),
                data_home: data_home.unwrap_or_default(),
                claude_config: None,
                codex_home: None,
            },
        }
    }
}

/// A location pattern as a root and the components under it.
///
/// `~` is the home directory, `{data_home}` the data home and a leading `/` the
/// filesystem's root; a pattern with none of them names nothing this reader can
/// look under, which is a table mistake rather than a missing session.
/// `{cwd_slug}` becomes this format's name for `cwd`, and every other
/// placeholder stays `*`: a chat looks for a session it was never told the id
/// of.
pub(crate) fn pattern_parts(
    location: &str,
    roots: &Roots,
    cwd: &Path,
    format: TranscriptFormat,
) -> Option<(PathBuf, Vec<String>)> {
    let (root, body) = if let Some(rest) = location
        .strip_prefix("{data_home}/")
        .or_else(|| (location == "{data_home}").then_some(""))
    {
        (roots.data_home.clone(), rest)
    } else if let Some(rest) = location.strip_prefix("~/") {
        (roots.home.clone(), rest)
    } else {
        (PathBuf::from("/"), location.strip_prefix('/')?)
    };
    let slug = cwd_slug(format, cwd);
    let components = body
        .split('/')
        .filter(|raw| !raw.is_empty())
        .map(|raw| {
            let mut text = raw.replace("{cwd_slug}", &slug);
            text = text.replace("{session}", "*");
            for placeholder in ["{yyyy}", "{mm}", "{dd}"] {
                text = text.replace(placeholder, "*");
            }
            text
        })
        .collect();
    Some((root, components))
}

/// A location with no wildcards as a path, for a store or a database whose file
/// is named outright.
pub(crate) fn expand_path(location: &str, roots: &Roots) -> Option<PathBuf> {
    if let Some(rest) = location.strip_prefix("{data_home}/") {
        return Some(roots.data_home.join(rest));
    }
    if let Some(rest) = location.strip_prefix("~/") {
        return Some(roots.home.join(rest));
    }
    location.starts_with('/').then(|| PathBuf::from(location))
}

/// Resolves the longest existing prefix of `path`, then re-appends the rest.
pub(crate) fn canonicalize_existing_prefix(path: &Path) -> Option<PathBuf> {
    if let Ok(resolved) = path.canonicalize() {
        return Some(resolved);
    }
    let mut tail = Vec::new();
    let mut at = path;
    while let Some(parent) = at.parent() {
        tail.push(at.file_name()?);
        if let Ok(mut resolved) = parent.canonicalize() {
            resolved.extend(tail.iter().rev());
            return Some(resolved);
        }
        at = parent;
    }
    None
}

/// The name `format`'s program gives `cwd` as one folder.
///
/// Each program has its own folding rule, and a chat is only found when the
/// rule is the program's rather than an approximation of it:
///
/// * Claude Code folds *every* character that is not an ASCII letter or digit
///   into `-`, keeping the leading separator (`/work/my_repo.v2` becomes
///   `-work-my-repo-v2`). A folded name longer than 200 characters is cut
///   there and suffixed with `-<base36 hash of the whole path>`, so two deep
///   paths that share a prefix do not collide.
/// * pi drops the leading separator, folds `/`, `\` and `:` into `-` and wraps
///   the result in `--…--` (`/work/my_repo.v2` becomes
///   `--work-my_repo.v2--`: an underscore or a dot stays as it is).
///
/// Both rules are the programs' own: Claude Code's is `bD`/`k`/`Pe` in
/// `/opt/homebrew/Caskroom/claude-code/2.1.311/claude` and pi's is
/// `getDefaultSessionDirPath` in
/// `@earendil-works/pi-coding-agent/dist/core/session-manager.js` (1.4.0), and
/// the shapes they produce were checked against the folders both wrote on this
/// machine.
pub fn cwd_slug(format: TranscriptFormat, cwd: &Path) -> String {
    // A record names the directory the program saw, which on macOS is the
    // resolved `/private/var/…` form, while the service may hold the symlinked
    // one (`/tmp/…`). The slug is built from the resolved path, so both spell
    // the same folder.
    // A worktree that is gone cannot be resolved itself: its nearest existing
    // ancestor is, and the rest is put back, so `/tmp/x` still meets
    // `-private-tmp-x` after the directory was deleted.
    let resolved = canonicalize_existing_prefix(cwd);
    let cwd: &Path = resolved.as_deref().unwrap_or(cwd);
    let text = cwd.to_string_lossy();
    match format {
        TranscriptFormat::ClaudeJsonl => claude_slug(&text),
        TranscriptFormat::PiJsonl => format!(
            "--{}--",
            text.trim_start_matches(['/', '\\'])
                .replace(['/', '\\', ':'], "-")
        ),
        // Codex's date tree, OpenCode's store and its database name no
        // directory; this is only ever fed to `{cwd_slug}` in a pattern, which
        // none of them use.
        _ => text.replace(['/', '\\'], "-"),
    }
}

/// The length Claude Code folds a project name to before it hashes the path.
///
/// A shorter name is the fold alone; a longer one is the first this many
/// characters of the fold, a `-`, and six base-36 digits of a hash of the whole
/// path (see [`cwd_slug`]).
const CLAUDE_SLUG_MAX: usize = 200;

/// Claude Code's project folder name for a directory.
///
/// The fold is `replace(/[^a-zA-Z0-9]/g, "-")` over the path, which is why an
/// underscore and a dot both become `-` (the gate's real session lived in
/// `…-xm09k80000gn-T-hp-…`, not `…-xm09k80000gn_T_hp-…`).
fn claude_slug(path: &str) -> String {
    let folded: String = path
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    // JavaScript counts UTF-16 code units, not `char`s: the cut can differ for a
    // path holding an astral character. A path that long is not a path a person
    // has, and the hash keeps the name unique either way.
    if folded.chars().count() <= CLAUDE_SLUG_MAX {
        return folded;
    }
    let head: String = folded.chars().take(CLAUDE_SLUG_MAX).collect();
    format!("{head}-{}", base36_hash(path))
}

/// The hash Claude Code puts on a folded name that was too long: its `Ome`
/// function (`e = (e << 5) - e + c | 0`, i.e. a Java-style string hash) over the
/// whole path, as the absolute value in base 36.
fn base36_hash(path: &str) -> String {
    let mut hash: i32 = 0;
    for unit in path.encode_utf16() {
        hash = hash
            .wrapping_shl(5)
            .wrapping_sub(hash)
            .wrapping_add(i32::from(unit));
    }
    // The program takes the absolute value of the signed 32-bit result, which is
    // why `i32::MIN` is widened before it is negated.
    let magnitude = i64::from(hash).unsigned_abs();
    let mut digits = String::new();
    let mut rest = magnitude;
    loop {
        let digit = (rest % 36) as u32;
        digits.push(std::char::from_digit(digit, 36).unwrap_or('0'));
        rest /= 36;
        if rest == 0 {
            break;
        }
    }
    digits.chars().rev().collect()
}

/// Run `visit` over every file `components` names under `root`.
///
/// A component holding `*` matches each entry of the directory above it, which
/// is how a session with no id is found; anything else is one path step, and a
/// step that is not there simply ends that branch of the search.
pub(crate) fn walk(root: &Path, components: &[String], at: usize, visit: &mut impl FnMut(&Path)) {
    let Some(head) = components.get(at) else {
        return;
    };
    let last = at + 1 == components.len();
    let wildcard = head.contains('*');
    if !wildcard {
        let path = root.join(head);
        if last {
            if path.is_file() {
                visit(&path);
            }
        } else {
            walk(&path, components, at + 1, visit);
        }
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !matches_name(head, &name) {
            continue;
        }
        if last {
            let path = entry.path();
            if path.is_file() {
                visit(&path);
            }
        } else {
            walk(&entry.path(), components, at + 1, visit);
        }
    }
}

/// Whether `name` matches a component pattern, where `*` is any run of
/// characters (including none) inside the one component.
pub fn matches_name(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let mut rest = name;
    for (index, part) in parts.iter().enumerate() {
        if index == 0 {
            let Some(after) = rest.strip_prefix(part) else {
                return false;
            };
            rest = after;
            continue;
        }
        if index == parts.len() - 1 {
            return rest.ends_with(part);
        }
        match rest.find(part) {
            Some(found) => rest = &rest[found + part.len()..],
            None => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::Path;

    use super::{
        CLAUDE_SLUG_MAX, Message, Role, TranscriptFormat, claude_person, clip, cwd_slug,
        matches_name, parse_line, parse_messages, summary_of, whole_lines,
    };

    fn line(value: &serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(value).unwrap()
    }

    #[test]
    fn a_star_matches_inside_one_component() {
        assert!(matches_name("*.jsonl", "session.jsonl"));
        assert!(matches_name("rollout-*.jsonl", "rollout-2026-11-03.jsonl"));
        assert!(matches_name("--x--", "--x--"));
        assert!(!matches_name("*.jsonl", "session.json"));
        assert!(!matches_name("rollout-*.jsonl", "session.jsonl"));
    }

    #[test]
    fn each_program_folds_a_path_its_own_way() {
        let cwd = Path::new("/Users/me/.herdr/worktrees/repo");
        assert_eq!(
            cwd_slug(TranscriptFormat::ClaudeJsonl, cwd),
            "-Users-me--herdr-worktrees-repo"
        );
        assert_eq!(
            cwd_slug(TranscriptFormat::PiJsonl, cwd),
            "--Users-me-.herdr-worktrees-repo--"
        );
    }

    /// The gate bug this fix is about: Claude Code folds `_` and every other
    /// non-alphanumeric character too, so a transcript under
    /// `…/hp-501/210041/SHP-60/repo2` is in `…-hp-501-…`, whose parent has an
    /// underscore in it (`xm09k80000gn_T_hp`). These are real folder names from
    /// this machine's `~/.claude/projects`, paired with the `cwd` their own
    /// session records.
    #[test]
    fn claude_folds_everything_that_is_not_alphanumeric() {
        for (cwd, folder) in [
            (
                "/private/var/folders/kl/8t4rp31969n3ts1h9_xm09k80000gn/T/hp-501/210041/SHP-60/repo2",
                "-private-var-folders-kl-8t4rp31969n3ts1h9-xm09k80000gn-T-hp-501-210041-SHP-60-repo2",
            ),
            (
                "/private/var/folders/kl/8t4rp31969n3ts1h9_xm09k80000gn/T/hp-501/210041/SHP-60/repo",
                "-private-var-folders-kl-8t4rp31969n3ts1h9-xm09k80000gn-T-hp-501-210041-SHP-60-repo",
            ),
            (
                "/private/var/folders/kl/8t4rp31969n3ts1h9_xm09k80000gn/T/hp-501/210041/SHP-26/claudemode.SqCv",
                "-private-var-folders-kl-8t4rp31969n3ts1h9-xm09k80000gn-T-hp-501-210041-SHP-26-claudemode-SqCv",
            ),
            (
                "/private/var/folders/kl/8t4rp31969n3ts1h9_xm09k80000gn/T/hp-501/210041/SHP-60/home/.shprd/reviews/m10h/zeta-a1",
                "-private-var-folders-kl-8t4rp31969n3ts1h9-xm09k80000gn-T-hp-501-210041-SHP-60-home--shprd-reviews-m10h-zeta-a1",
            ),
        ] {
            assert_eq!(
                cwd_slug(TranscriptFormat::ClaudeJsonl, Path::new(cwd)),
                folder,
                "{cwd}"
            );
        }
    }

    /// The space a path has in it is folded like any other character, and a
    /// path with no such characters folds to itself.
    #[test]
    fn claude_folds_spaces_and_keeps_alphanumerics() {
        assert_eq!(
            cwd_slug(TranscriptFormat::ClaudeJsonl, Path::new("/work/my repo")),
            "-work-my-repo"
        );
        assert_eq!(
            cwd_slug(TranscriptFormat::ClaudeJsonl, Path::new("/work/v2.1_repo")),
            "-work-v2-1-repo"
        );
    }

    /// A folded name Claude Code would cut gets the cut and the hash, exactly as
    /// the CLI's own `bD` builds it (checked against the CLI's functions with
    /// the same two paths).
    #[test]
    fn a_very_long_claude_path_is_cut_and_hashed() {
        let long = format!("/Users/me/projects/{}", "a".repeat(200));
        let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, Path::new(&long));
        assert_eq!(slug.len(), CLAUDE_SLUG_MAX + 1 + 6, "{slug}");
        assert!(slug.starts_with("-Users-me-projects-aaa"), "{slug}");
        assert!(slug.ends_with("-6ihb7w"), "{slug}");
        // Two paths that agree over the cut but differ after it are two folders,
        // which is the whole reason for the hash.
        let other = format!("{long}b");
        assert_ne!(
            cwd_slug(TranscriptFormat::ClaudeJsonl, Path::new(&other)),
            slug
        );
        // A name exactly at the limit is not cut at all.
        let at_limit = format!("/{}", "b".repeat(CLAUDE_SLUG_MAX - 1));
        assert_eq!(at_limit.chars().count(), CLAUDE_SLUG_MAX);
        let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, Path::new(&at_limit));
        assert_eq!(slug, at_limit.replace('/', "-"));
    }

    /// pi leaves an underscore and a dot alone: its rule is separators only.
    #[test]
    fn pi_keeps_underscores_and_dots_and_folds_only_separators() {
        assert_eq!(
            cwd_slug(TranscriptFormat::PiJsonl, Path::new("/work/my_repo.v2/sub")),
            "--work-my_repo.v2-sub--"
        );
        // A Windows-shaped path, which pi folds the same way.
        assert_eq!(
            cwd_slug(TranscriptFormat::PiJsonl, Path::new("C:\\work\\repo")),
            "--C--work-repo--"
        );
    }

    #[test]
    fn a_claude_user_message_is_the_persons_words() {
        let value = serde_json::json!({
            "type": "user",
            "isSidechain": false,
            "timestamp": "2026-11-04T23:49:25.622Z",
            "message": {"role": "user", "content": "  hello there  "}
        });
        let message = parse_line(TranscriptFormat::ClaudeJsonl, &line(&value)).unwrap();
        assert_eq!(message.role, Role::User);
        assert_eq!(message.text, "hello there");
        assert!(message.tools.is_empty());
        assert_eq!(message.at_ms, Some(1_793_836_165_622));
    }

    /// A mid-turn message as each program records it: Claude writes it after
    /// the reply it interrupted but stamps it with the send time, so the page
    /// is out of time order and the client places it; Codex and pi write it
    /// when it is delivered, in time order, with their own stamp.
    #[test]
    fn a_mid_turn_message_keeps_its_own_send_time_for_each_program() {
        let at = |lines: &[serde_json::Value], format| -> Vec<(Role, Option<i64>)> {
            let mut bytes = Vec::new();
            for value in lines {
                bytes.extend(line(value));
                bytes.push(b'\n');
            }
            let mut delivered = super::Delivered::default();
            let mut out = Vec::new();
            for raw in bytes.split(|b| *b == b'\n') {
                let queued = super::is_queued_line(format, raw);
                for message in super::parse_messages(format, raw) {
                    if delivered.admit(&message, queued) {
                        out.push((message.role, message.at_ms));
                    }
                }
            }
            out
        };
        let claude = at(
            &[
                serde_json::json!({"type": "assistant", "timestamp": "2026-12-19T09:57:00.000Z",
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "done"}]}}),
                serde_json::json!({"type": "attachment", "timestamp": "2026-12-19T09:56:00.000Z",
                    "attachment": {"type": "queued_command", "prompt": "also this"}}),
            ],
            TranscriptFormat::ClaudeJsonl,
        );
        assert_eq!(claude.len(), 2);
        assert!(
            claude[1].1 < claude[0].1,
            "the queued line is stamped before the reply before it"
        );
        let codex = at(
            &[
                serde_json::json!({"type": "response_item", "timestamp": "2026-12-19T09:56:00.000Z",
                    "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "also this"}]}}),
                serde_json::json!({"type": "response_item", "timestamp": "2026-12-19T09:57:00.000Z",
                    "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "done"}]}}),
            ],
            TranscriptFormat::CodexJsonl,
        );
        assert_eq!(codex.len(), 2);
        assert!(codex[0].1 < codex[1].1);
        let pi = at(
            &[
                serde_json::json!({"type": "message", "timestamp": "2026-12-19T09:56:00.000Z",
                    "message": {"role": "user", "content": [{"type": "text", "text": "also this"}]}}),
                serde_json::json!({"type": "message", "timestamp": "2026-12-19T09:57:00.000Z",
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "done"}]}}),
            ],
            TranscriptFormat::PiJsonl,
        );
        assert_eq!(pi.len(), 2);
        assert!(pi[0].1 < pi[1].1);
        let agy = at(
            &[
                serde_json::json!({"type": "USER_INPUT", "created_at": "2026-12-19T09:56:00.000Z",
                    "content": "<USER_REQUEST>also this</USER_REQUEST>"}),
                serde_json::json!({"type": "PLANNER_RESPONSE", "created_at": "2026-12-19T09:57:00.000Z",
                    "content": "done"}),
            ],
            TranscriptFormat::AntigravityJsonl,
        );
        assert_eq!(agy.len(), 2);
        assert!(agy[0].1.is_some() && agy[0].1 < agy[1].1);
    }

    #[test]
    fn an_opencode_mid_turn_message_keeps_its_own_send_time() {
        // Both of OpenCode's shapes (folder and database) fold a header and its
        // parts through `fold_opencode`, and the header's `time.created` is
        // the send time.
        let user = super::fold_opencode(
            &serde_json::json!({"role": "user", "time": {"created": 1_797_674_160_000_i64}}),
            &[serde_json::json!({"type": "text", "text": "also this"})],
        )
        .unwrap();
        let reply = super::fold_opencode(
            &serde_json::json!({"role": "assistant", "time": {"created": 1_797_674_220_000_i64}}),
            &[serde_json::json!({"type": "text", "text": "done"})],
        )
        .unwrap();
        assert_eq!(user.role, Role::User);
        assert!(user.at_ms.is_some() && user.at_ms < reply.at_ms);
    }

    #[test]
    fn a_claude_subagent_line_is_not_a_message() {
        let value = serde_json::json!({
            "type": "user",
            "isSidechain": true,
            "message": {"role": "user", "content": "inside a subagent"}
        });
        assert!(parse_line(TranscriptFormat::ClaudeJsonl, &line(&value)).is_none());
    }

    #[test]
    fn a_claude_tool_result_is_not_a_message_of_its_own() {
        let value = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "output"}
            ]}
        });
        assert!(parse_line(TranscriptFormat::ClaudeJsonl, &line(&value)).is_none());
    }

    #[test]
    fn a_claude_reply_keeps_its_tool_calls_summarised() {
        let value = serde_json::json!({
            "type": "assistant",
            "message": {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "hmm"},
                {"type": "text", "text": "Let me look."},
                {"type": "tool_use", "name": "Bash", "input": {"command": "ls\nsecond"}}
            ]}
        });
        let message = parse_line(TranscriptFormat::ClaudeJsonl, &line(&value)).unwrap();
        assert_eq!(message.text, "Let me look.");
        assert_eq!(message.tools.len(), 1);
        assert_eq!(message.tools[0].name, "Bash");
        assert_eq!(message.tools[0].summary, "ls");
    }

    #[test]
    fn shprd_news_is_a_news_message_not_raw_tags() {
        // SHPR-65 bug 5: the service types its news into the coordinator, and a
        // paste's wrapper tags (one with an attribute, one with its slash
        // escaped) came out around it as text.
        let pasted = "<pasted_content id=\"56ab\">\n\
            <shprd-news task=\"T7\" event=\"needs-you\">T7 needs you: Should pow handle negative exponents? (Add pow)</shprd-news>\n\
            <shprd-news task=\"T10\" event=\"landed\">T10 is done (Create docs/b.md)</shprd-news>\n\
            <\\/pasted_content id=\"56ab\">";
        let value = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": pasted}
        });
        let message = parse_line(TranscriptFormat::ClaudeJsonl, &line(&value)).unwrap();
        assert_eq!(message.role, Role::News);
        assert_eq!(
            message.text,
            "T7 needs you: Should pow handle negative exponents? (Add pow)\nT10 is done (Create docs/b.md)"
        );
        assert!(!message.text.contains('<'), "{}", message.text);
        // A person's own words are still theirs.
        let said = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": "start T3 please"}
        });
        let message = parse_line(TranscriptFormat::ClaudeJsonl, &line(&said)).unwrap();
        assert_eq!(message.role, Role::User);
    }

    #[test]
    fn lines_the_service_types_are_news_never_the_persons_bubble() {
        let parse = |text: &str| {
            let value =
                serde_json::json!({"type": "user", "message": {"role": "user", "content": text}});
            parse_messages(TranscriptFormat::ClaudeJsonl, &line(&value))
        };
        // The restart notice, prefixed (the maintainer's bug).
        let restart = parse(
            "[from shprd] shprd restarted and is now running version 0.1.1+5.gff74dfe7 (commit ff74dfe7c).",
        );
        assert_eq!(restart.len(), 1);
        assert_eq!(restart[0].role, Role::News);
        assert_eq!(
            restart[0].text,
            "shprd restarted and is now running version 0.1.1+5.gff74dfe7 (commit ff74dfe7c)."
        );
        // Prefixed tagged news: no mark and no tags shown.
        let tagged = parse(
            "[from shprd] <shprd-news task=\"T7\" event=\"needs-you\">T7 needs you: pick one</shprd-news>",
        );
        assert_eq!(tagged.len(), 1);
        assert_eq!(tagged[0].role, Role::News);
        assert_eq!(tagged[0].text, "T7 needs you: pick one");
        // A hand-off brief, a nudge and a start note carry the mark too.
        for text in [
            "[from shprd] You are the worker for SHP-1.\nRead the brief.",
            "[from shprd] Please carry on; the last turn was cut off by the model's provider.",
            "[from shprd] Start note: use the staging key.",
        ] {
            let got = parse(text);
            assert_eq!(got.len(), 1, "{text}");
            assert_eq!(got[0].role, Role::News, "{text}");
            assert!(!got[0].text.contains("[from shprd]"), "{}", got[0].text);
        }
        // The person's own words, even ones that mention shprd, stay theirs.
        for text in [
            "start T3 please",
            "what does [from shprd] mean in the chat?",
        ] {
            let got = parse(text);
            assert_eq!(got.len(), 1);
            assert_eq!(got[0].role, Role::User, "{text}");
            assert_eq!(got[0].text, text);
        }
        // Tagged news with the person's words beside it: two messages, the
        // words stay a user bubble.
        let mixed = parse(
            "<shprd-news task=\"T7\" event=\"landed\">T7 is done</shprd-news>\nmerge it please",
        );
        assert_eq!(mixed.len(), 2);
        assert_eq!(
            (mixed[0].role, mixed[0].text.as_str()),
            (Role::News, "T7 is done")
        );
        assert_eq!(
            (mixed[1].role, mixed[1].text.as_str()),
            (Role::User, "merge it please")
        );
    }

    #[test]
    fn hc_markup_is_never_shown_raw() {
        let parse = |role: &str, text: &str| {
            let value =
                serde_json::json!({"type": role, "message": {"role": role, "content": text}});
            parse_line(TranscriptFormat::ClaudeJsonl, &line(&value))
        };
        // A host notice has no sender: a muted news line, never the person's.
        let notice = parse("user", "<hc>t9v exited (signal 1). Read: hc read t9v</hc>").unwrap();
        assert_eq!(notice.role, Role::News);
        assert_eq!(notice.text, "t9v exited (signal 1). Read: hc read t9v");
        // Another agent's message is a news line with its words.
        let from = parse("user", "<hc from=\"t7 herd-1\">Done, see the PR.</hc>").unwrap();
        assert_eq!(from.role, Role::News);
        assert_eq!(from.text, "Done, see the PR.");
        // Self-closing tags and a reply-to line go, the words stay.
        let reply = parse("user", "<hc reply-to=\"first words\"/>\nyes, merge it").unwrap();
        assert_eq!(reply.role, Role::User);
        assert_eq!(reply.text, "yes, merge it");
        // Malformed wrappers never panic.
        let _ = parse("user", "<hc</hc>");
        // A reply that is only a tag shows nothing.
        assert!(parse("assistant", "<hc no-reply/>").is_none());
        let said = parse("assistant", "Merged.\n<hc suggest=\"show me the diff\"/>").unwrap();
        assert_eq!(said.text, "Merged.");
        // Code keeps its tags.
        let code = parse("assistant", "Write `<hc react=\"👀\"/>` on a line").unwrap();
        assert!(code.text.contains("<hc react"), "{}", code.text);
        // A task mention's block goes whole.
        let task = parse(
            "user",
            "look at <hc task=\"T1\" title=\"x\">prompt</hc>this",
        )
        .unwrap();
        assert!(!task.text.contains("<hc"), "{}", task.text);
        // A notice among other words goes whole; a sender's wrapper keeps its words.
        let mixed = parse("user", "ok\n<hc>t9v exited (signal 1)</hc>\nnext").unwrap();
        assert_eq!(mixed.text, "ok\nnext");
        let from = parse("user", "see <hc from=\"t7 x\">done</hc> ok").unwrap();
        assert_eq!(from.text, "see done ok");
    }

    #[test]
    fn a_pastes_closing_tag_with_an_attribute_or_an_escaped_slash_is_removed() {
        for close in ["</pasted_content id=\"9\">", "<\\/pasted_content id=\"9\">"] {
            let text = format!("<pasted_content id=\"9\">hello{close}");
            let value =
                serde_json::json!({"type": "user", "message": {"role": "user", "content": text}});
            let message = parse_line(TranscriptFormat::ClaudeJsonl, &line(&value)).unwrap();
            assert_eq!(message.text, "hello", "{close}");
        }
    }

    #[test]
    fn a_pi_reply_carries_its_calls_and_its_result_is_skipped() {
        let assistant = serde_json::json!({
            "type": "message",
            "message": {
                "role": "assistant",
                "timestamp": 1794616781220i64,
                "content": [
                    {"type": "thinking", "thinking": "first"},
                    {"type": "text", "text": "On it."},
                    {"type": "toolCall", "name": "read", "arguments": {"path": "src/lib.rs"}}
                ]
            }
        });
        let message = parse_line(TranscriptFormat::PiJsonl, &line(&assistant)).unwrap();
        assert_eq!(message.text, "On it.");
        assert_eq!(message.tools[0].summary, "src/lib.rs");
        assert_eq!(message.at_ms, Some(1_794_616_781_220));
        let result = serde_json::json!({
            "type": "message",
            "message": {"role": "toolResult", "content": [{"type": "text", "text": "ok"}]}
        });
        assert!(parse_line(TranscriptFormat::PiJsonl, &line(&result)).is_none());
    }

    #[test]
    fn a_codex_developer_message_is_not_shown_and_a_call_is() {
        let developer = serde_json::json!({
            "type": "response_item",
            "payload": {"type": "message", "role": "developer", "content": [
                {"type": "input_text", "text": "You are Codex."}
            ]}
        });
        assert!(parse_line(TranscriptFormat::CodexJsonl, &line(&developer)).is_none());
        let call = serde_json::json!({
            "type": "response_item",
            "timestamp": "2026-11-03T00:16:05.000Z",
            "payload": {"type": "custom_tool_call", "name": "exec", "input": "const a = 1;\nmore"}
        });
        let message = parse_line(TranscriptFormat::CodexJsonl, &line(&call)).unwrap();
        assert!(message.text.is_empty());
        assert_eq!(message.tools[0].name, "exec");
        assert_eq!(message.tools[0].summary, "const a = 1;");
    }

    #[test]
    fn a_half_written_last_line_is_left_for_the_next_read() {
        let complete = br#"{"type":"user"}"#;
        let mut buffer = complete.to_vec();
        buffer.push(b'\n');
        buffer.extend_from_slice(br#"{"type":"assis"#);
        let (body, consumed) = whole_lines(&buffer, false);
        assert_eq!(body, &buffer[..complete.len() + 1]);
        assert_eq!(consumed, complete.len() + 1);
    }

    #[test]
    fn a_complete_last_line_with_no_newline_is_read() {
        let buffer = br#"{"type":"user"}"#;
        let (body, consumed) = whole_lines(buffer, true);
        assert_eq!(body, buffer.as_slice());
        assert_eq!(consumed, buffer.len());
        let (body, consumed) = whole_lines(buffer, false);
        assert!(body.is_empty());
        assert_eq!(consumed, 0);
    }

    #[test]
    fn the_clis_own_lines_are_not_the_persons_words() {
        // A local command's caveat, its slash command and its output: real
        // lines from a session on this machine.
        let caveat = "<local-command-caveat>Caveat: The messages below were generated by the user while running local commands.</local-command-caveat>";
        assert!(claude_person(caveat).is_none());
        let output = "<local-command-stdout>Login successful</local-command-stdout>";
        assert!(claude_person(output).is_none());
        assert!(claude_person("[Request interrupted by user]").is_none());
        // A slash command is the person's: the CLI's three tags become the
        // command they typed.
        let command = "<command-name>/login</command-name>\n            <command-message>login</command-message>\n            <command-args></command-args>";
        assert_eq!(claude_person(command).as_deref(), Some("/login"));
        let with_args = "<command-name>/model</command-name><command-args>opus</command-args>";
        assert_eq!(claude_person(with_args).as_deref(), Some("/model opus"));
    }

    #[test]
    fn a_wrapper_around_the_persons_words_is_removed_and_their_words_kept() {
        // A paste the CLI wrapped: the tags are the CLI's, the text is theirs.
        let pasted = "<pasted_content id=\"6fd4\">\nRead the run log.\n</pasted_content>";
        assert_eq!(claude_person(pasted).as_deref(), Some("Read the run log."));
        // A system reminder inside a real message: the reminder goes, the
        // question stays.
        let reminded = "What changed?\n<system-reminder>You are low on context.</system-reminder>";
        assert_eq!(claude_person(reminded).as_deref(), Some("What changed?"));
        // Nothing but a reminder is no message at all.
        assert!(claude_person("<system-reminder>Context left: 1%</system-reminder>").is_none());
    }

    #[test]
    fn codexs_own_user_blocks_are_skipped_but_a_mixed_turn_keeps_the_words() {
        let brief =
            "# AGENTS.md instructions for /work/repo\n\n<INSTRUCTIONS>Read it.</INSTRUCTIONS>";
        assert!(super::codex_injected(brief));
        assert!(super::codex_injected(
            "<environment_context>\n  <cwd>/work/repo</cwd>\n</environment_context>"
        ));
        assert!(!super::codex_injected("Review the diff on branch work/12."));
        let mixed = serde_json::json!([
            {"type": "input_text", "text": "<environment_context><cwd>/work/repo</cwd></environment_context>"},
            {"type": "input_text", "text": "Review the diff."}
        ]);
        assert_eq!(
            super::texts_where(&mixed, &["input_text"], |text| !super::codex_injected(text)),
            "Review the diff."
        );
    }

    #[test]
    fn a_codex_turn_of_only_injected_blocks_is_no_message() {
        let value = serde_json::json!({
            "type": "response_item",
            "timestamp": "2026-11-03T00:16:03.000Z",
            "payload": {"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "<environment_context><cwd>/work/repo</cwd></environment_context>"},
                {"type": "input_text", "text": "# AGENTS.md instructions for /work/repo"}
            ]}
        });
        assert!(parse_line(TranscriptFormat::CodexJsonl, &line(&value)).is_none());
    }

    #[test]
    fn a_long_summary_is_cut_at_a_row_length() {
        let value = serde_json::json!({"command": "x".repeat(400)});
        let summary = summary_of(&value);
        assert_eq!(summary.chars().count(), 121);
        assert!(summary.ends_with('…'));
        assert_eq!(clip("one\ntwo"), "one");
    }
    /// A recorded Claude Code conversation, read the way a page reads it: the
    /// real `read` (from the start) and `read_tail`, through the delivery check,
    /// which must agree.
    fn claude_fixture(name: &str) -> Vec<Message> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude-attachments")
            .join(name);
        let transcript = super::Transcript {
            format: TranscriptFormat::ClaudeJsonl,
            session: "fixture".to_owned(),
            source: super::Source::File(path),
        };
        let forward = transcript.read("").unwrap().messages;
        let tail = transcript.read_tail().unwrap().messages;
        assert_eq!(forward, tail, "the two reads of {name} differ");
        forward
    }

    #[test]
    fn a_claude_message_with_a_screenshot_is_one_message_with_its_file() {
        let messages = claude_fixture("text-image.jsonl");
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0].role, Role::User);
        assert_eq!(messages[0].text, "leftover repo space can't be deleted");
        assert_eq!(
            messages[0].attachments,
            [
                "/Users/x/repo/.shprd/attachments/1796483719315-1/1-Screenshot_2026-12-05_at_10.15.03_PM.png"
            ]
        );
    }

    #[test]
    fn a_claude_image_alone_is_one_message_of_just_its_file() {
        let messages = claude_fixture("image-only.jsonl");
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0].text, "");
        assert_eq!(messages[0].attachments.len(), 1);
    }

    #[test]
    fn two_claude_images_are_one_message_with_two_files_and_the_next_stays_apart() {
        let messages = claude_fixture("two-images.jsonl");
        assert_eq!(messages.len(), 2, "{messages:?}");
        assert_eq!(messages[0].text, "compare these");
        assert_eq!(messages[0].attachments.len(), 2);
        assert!(messages[0].attachments[1].ends_with("2-b.png"));
        assert_eq!(messages[1].text, "and a plain follow-up");
        assert!(messages[1].attachments.is_empty());
    }

    const RESIZE_NOTE: &str = "[Image: original 3840x2160, displayed at 2576x1449. Multiply coordinates by 1.49 to map to original image.]";

    #[test]
    fn claudes_resize_note_alone_is_not_a_message() {
        let value = serde_json::json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "text", "text": RESIZE_NOTE}
        ]}});
        assert!(parse_line(TranscriptFormat::ClaudeJsonl, &line(&value)).is_none());
    }

    #[test]
    fn claudes_resize_note_beside_a_tool_result_is_dropped() {
        let value = serde_json::json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
            {"type": "text", "text": RESIZE_NOTE}
        ]}});
        assert!(parse_line(TranscriptFormat::ClaudeJsonl, &line(&value)).is_none());
    }

    #[test]
    fn claudes_resize_note_inside_typed_words_leaves_the_words() {
        let text = format!("look at this\n{RESIZE_NOTE}");
        let value =
            serde_json::json!({"type": "user", "message": {"role": "user", "content": text}});
        let message = parse_line(TranscriptFormat::ClaudeJsonl, &line(&value)).unwrap();
        assert_eq!(message.text, "look at this");
        assert!(!message.awaits_files);
    }

    #[test]
    fn a_typed_message_that_mentions_image_still_shows() {
        let said = serde_json::json!({"type": "user", "message": {"role": "user", "content": "the [Image: original] tag is odd"}});
        let message = parse_line(TranscriptFormat::ClaudeJsonl, &line(&said)).unwrap();
        assert_eq!(message.text, "the [Image: original] tag is odd");
    }

    #[test]
    fn a_program_that_does_not_rewrite_shows_words_and_files_too() {
        let said = serde_json::json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": "what is this?\n\nAttached file (open it with your file tools):\n/r/.shprd/attachments/1/a.txt"}
        ]}});
        let message = parse_line(TranscriptFormat::CodexJsonl, &line(&said)).unwrap();
        assert_eq!(message.text, "what is this?");
        assert_eq!(message.attachments, ["/r/.shprd/attachments/1/a.txt"]);
    }

    #[test]
    fn a_person_who_writes_the_word_attached_keeps_their_words() {
        let said = serde_json::json!({"type": "user", "message": {"role": "user", "content": "Attached file is the log, see [Image] below"}});
        let message = parse_line(TranscriptFormat::ClaudeJsonl, &line(&said)).unwrap();
        assert_eq!(message.text, "Attached file is the log, see [Image] below");
        assert!(message.attachments.is_empty());
    }
}
