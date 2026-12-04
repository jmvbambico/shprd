//! The append-only JSONL event log.
//!
//! One file per run (`<repo>/.shprd/events.jsonl`), one [`Event`] per line,
//! `\n`-terminated. Appends take an exclusive lock on the file so two writers
//! cannot interleave a line or reuse a `seq`. Reads are strict about shape: a
//! complete line that is not JSON, or a sequence that skips, is an error. Two
//! things are tolerated. A torn final line (a crash mid-write) is never an
//! event, even when it parses; an append drops such a tail before writing, so
//! the next event still starts a clean line. And a line whose `kind` this build
//! does not know (a newer build wrote it) is kept as an opaque
//! [`EventKind::Unknown`] the fold skips, so a rollback does not lock a person
//! out of their run.
//!
//! Reading is incremental: [`EventLog::load`] keeps, per process and per log,
//! the byte offset it has read to and the state folded so far, and reads and
//! folds only the lines appended since. The cache is checked against the file
//! on every call (its identity, its first line and the last line folded), so a
//! log that was replaced or rewritten is read again from the start.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use serde::Deserialize;
use serde_json::Error as JsonError;

use crate::event::{Actor, Event, EventKind};
use crate::rules::RuleError;
use crate::state::RunState;

/// Wall-clock source, injectable so tests are deterministic.
pub trait Clock {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;
}

/// The real clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            Ok(elapsed) => u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            // Clock is set before the epoch: report the epoch rather than fail.
            Err(_) => 0,
        }
    }
}

/// What [`read_all`](EventLog::read_all) found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOutcome {
    /// Every event that parsed, in log order.
    pub events: Vec<Event>,
    /// True when the file ended mid-line: the final line had no trailing
    /// newline, so it was treated as a torn write from a crash and skipped,
    /// whether or not it parsed.
    pub truncated_tail: bool,
}

/// Anything that can go wrong reading or appending to the log.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    /// The log file could not be created, read or written.
    #[error("i/o error on {path}: {source}")]
    Io {
        /// The path involved.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// An event could not be turned into JSON.
    #[error("could not serialize event: {0}")]
    Serialize(#[from] JsonError),
    /// A complete line is not a valid event.
    #[error("corrupt event at line {line}: {source}")]
    Corrupt {
        /// 1-based line number.
        line: usize,
        /// Why it did not parse.
        source: JsonError,
    },
    /// `seq` did not continue the log.
    #[error("bad sequence at line {line}: expected {expected}, found {found}")]
    BadSequence {
        /// 1-based line number.
        line: usize,
        /// The sequence number that line should have carried.
        expected: u64,
        /// The sequence number it actually carried.
        found: u64,
    },
    /// The transition rules refused an event checked by
    /// [`EventLog::append_checked`].
    ///
    /// [`EventLog::append`] approves every event it is given, so it never
    /// returns this; a caller that lets the rules decide gets
    /// [`AppendError::Refused`] instead.
    #[error(transparent)]
    Refused(Box<RuleError>),
}

/// Why an append that checked the log it joins wrote nothing.
///
/// [`EventLog::append_checked`] holds the log's lock across the check and the
/// write, so the two cannot be split by another writer; this is what tells the
/// caller which half failed.
#[derive(Debug, thiserror::Error)]
pub enum AppendError {
    /// The transition rules refused the event, so nothing was written.
    #[error(transparent)]
    Refused(#[from] RuleError),
    /// The log could not be read or written.
    #[error(transparent)]
    Log(#[from] LogError),
}

/// A log read up to its last complete line, and folded.
///
/// Cloning one is cheap: the events and the state are shared. An event the
/// rules refuse at replay (a build with other rules wrote it) is skipped and
/// listed in [`Snapshot::skipped`]; the events after it still fold, so one
/// such event does not make every later read fail. A refused event changes
/// nothing in the state ([`RunState::apply`] checks before it mutates).
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    events: Arc<Vec<Arc<Event>>>,
    state: Arc<RunState>,
    skipped: Vec<(u64, RuleError)>,
    truncated_tail: bool,
}

impl Snapshot {
    /// Every event, in log order; an event's `seq` is its index plus one.
    pub fn events(&self) -> &Arc<Vec<Arc<Event>>> {
        &self.events
    }

    /// The folded state. Events the rules refused at replay are left out of it
    /// (see [`Snapshot::skipped`]); the error arm is kept for callers and is
    /// never produced.
    pub fn state(&self) -> Result<&Arc<RunState>, RuleError> {
        Ok(&self.state)
    }

    /// The `seq` and refusal of every event the fold skipped because the
    /// rules refuse it, in log order.
    pub fn skipped(&self) -> &[(u64, RuleError)] {
        &self.skipped
    }

    /// True when the file ended mid-line (see [`ReadOutcome::truncated_tail`]).
    pub fn truncated_tail(&self) -> bool {
        self.truncated_tail
    }

    /// The `seq` of the last event, or 0 for an empty log.
    pub fn last_seq(&self) -> u64 {
        self.events.last().map_or(0, |event| event.seq)
    }

    /// The `seq` the next append will carry.
    pub fn next_seq(&self) -> u64 {
        self.last_seq().saturating_add(1)
    }

    /// Checks `kinds`, caused by `actor` at `now_ms`, as one batch: each
    /// against the state the ones before it leave.
    ///
    /// A log that does not fold refuses everything with the rule it broke.
    pub fn check_batch(
        &self,
        actor: &Actor,
        kinds: &[EventKind],
        now_ms: u64,
    ) -> Result<(), RuleError> {
        let state = self.state()?;
        match kinds {
            [] => Ok(()),
            [one] => state.check_as(actor, one, now_ms),
            _ => {
                let mut probe = RunState::clone(state);
                let mut seq = self.next_seq();
                for kind in kinds {
                    probe.check_as(actor, kind, now_ms)?;
                    probe.apply(&Event {
                        seq,
                        at_ms: now_ms,
                        actor: actor.clone(),
                        kind: kind.clone(),
                    })?;
                    seq = seq.saturating_add(1);
                }
                Ok(())
            }
        }
    }
}

/// An open handle for appending to a run's event log.
#[derive(Debug)]
pub struct EventLog {
    path: PathBuf,
    next_seq: u64,
}

impl EventLog {
    /// Open (creating if needed) the log at `path`, with parent directories.
    ///
    /// Only the last complete line is read, to work out the next `seq`: the
    /// last one plus one, or 1 for an empty log. Every append works it out
    /// again under the lock anyway, because another process may have appended
    /// since.
    pub fn open(path: &Path) -> Result<Self, LogError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|source| LogError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        ensure_file(path)?;
        let next_seq = last_seq(path)?.saturating_add(1);
        Ok(Self {
            path: path.to_path_buf(),
            next_seq,
        })
    }

    /// The log file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The `seq` the next append will carry.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// The log at `path`, read and folded, catching up from what this process
    /// read last time.
    ///
    /// Only the bytes appended since the previous call are parsed and folded,
    /// so a reader that asks often pays for what changed, not for the whole
    /// log. The cache is verified against the file every time (the same file,
    /// the same first line, the same last folded line, no shorter than before);
    /// anything else is read again from the start.
    pub fn load(path: &Path) -> Result<Snapshot, LogError> {
        let file = File::open(path).map_err(|source| LogError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let entry = cache_entry(path);
        let mut cached = lock_entry(&entry);
        catch_up(&mut cached, &file, path)
    }

    /// Append one event and return it.
    ///
    /// The file is locked exclusively for the whole operation; the last `seq`
    /// is re-read under the lock because another process may have appended
    /// since this handle was opened. A torn final line left by a crash is
    /// truncated away first, so the new event never shares a line with it.
    /// Exactly one `\n`-terminated JSON line is written and flushed to disk
    /// before returning.
    ///
    /// This does not check the event against the transition rules: a caller
    /// that must not write a refused event uses [`EventLog::append_checked`],
    /// which does, with the lock held so two processes cannot both pass.
    pub fn append(
        &mut self,
        actor: Actor,
        kind: EventKind,
        clock: &dyn Clock,
    ) -> Result<Event, LogError> {
        match self.append_inner(actor, clock, move |_, _| Ok(vec![kind])) {
            Ok(Ok(events)) => one_event(events),
            Ok(Err(refused)) => Err(LogError::Refused(Box::new(refused))),
            Err(err) => Err(err),
        }
    }

    /// Append one event after `check` has approved it against the log it will
    /// join, all under the log's lock.
    ///
    /// [`EventLog::append`] leaves a window between a caller's check and the
    /// write: two processes that both check an event against the same state
    /// both write it, and a log that must fold (one `ask_raised` per ask, one
    /// run start) is then corrupt for every reader. This closes the window by
    /// checking under the lock: the second writer sees the first writer's event
    /// and is refused.
    ///
    /// `check` gets the log as it stands and the time the event will carry, so
    /// a rule that reads the clock judges the same instant the log records.
    pub fn append_checked<F>(
        &mut self,
        actor: Actor,
        kind: EventKind,
        clock: &dyn Clock,
        check: F,
    ) -> Result<Event, AppendError>
    where
        F: FnOnce(&Snapshot, u64) -> Result<(), RuleError>,
    {
        let built = move |snapshot: &Snapshot, now_ms: u64| {
            check(snapshot, now_ms)?;
            Ok(vec![kind])
        };
        match self.append_inner(actor, clock, built)? {
            Ok(events) => Ok(one_event(events)?),
            Err(refused) => Err(AppendError::Refused(refused)),
        }
    }

    /// Append one event that `build` makes from the log it will join, all
    /// under the log's lock.
    ///
    /// For an event whose content depends on what is already logged, such as
    /// a task id that is the next free one: the builder sees every event
    /// written so far, and no other writer can append between its read and
    /// the write, so two writers never build from the same state. A builder
    /// that refuses writes nothing.
    pub fn append_built<F>(
        &mut self,
        actor: Actor,
        clock: &dyn Clock,
        build: F,
    ) -> Result<Event, AppendError>
    where
        F: FnOnce(&Snapshot, u64) -> Result<EventKind, RuleError>,
    {
        let built = move |snapshot: &Snapshot, now_ms: u64| Ok(vec![build(snapshot, now_ms)?]);
        match self.append_inner(actor, clock, built)? {
            Ok(events) => Ok(one_event(events)?),
            Err(refused) => Err(AppendError::Refused(refused)),
        }
    }

    /// Append the events `build` makes, all or none, under one lock and in one
    /// write.
    ///
    /// For a decision that is more than one event (a failed gate and its card,
    /// an archive ref and the branch it archived): the events are checked and
    /// written under one lock in one `write`, so no refusal and no other writer
    /// can come between them, and a write that fails is cut back to where it
    /// started. What a crash in the middle of that `write` leaves is what the
    /// file system kept of it: whole lines are events, and a torn final line
    /// is not. A reader racing the write may see its first lines before the
    /// rest, as it would two single appends.
    pub fn append_batch<F>(
        &mut self,
        actor: Actor,
        clock: &dyn Clock,
        build: F,
    ) -> Result<Vec<Event>, AppendError>
    where
        F: FnOnce(&Snapshot, u64) -> Result<Vec<EventKind>, RuleError>,
    {
        match self.append_inner(actor, clock, build)? {
            Ok(events) => Ok(events),
            Err(refused) => Err(AppendError::Refused(refused)),
        }
    }

    /// Append `kinds` as one batch after the transition rules approve every
    /// one of them, each against the state the ones before it leave.
    ///
    /// The verbs' write path: [`Snapshot::check_batch`] under the lock, then
    /// [`EventLog::append_batch`].
    pub fn append_ruled(
        &mut self,
        actor: Actor,
        kinds: Vec<EventKind>,
        clock: &dyn Clock,
    ) -> Result<Vec<Event>, AppendError> {
        let check_actor = actor.clone();
        self.append_batch(actor, clock, move |snapshot, now_ms| {
            snapshot.check_batch(&check_actor, &kinds, now_ms)?;
            Ok(kinds)
        })
    }

    /// The one write path: lock, catch up, check, repair, write, unlock.
    ///
    /// The outer error is the log; the inner one is the check's refusal, and
    /// an inner `Err` means nothing was written.
    fn append_inner<F>(
        &mut self,
        actor: Actor,
        clock: &dyn Clock,
        build: F,
    ) -> Result<Result<Vec<Event>, RuleError>, LogError>
    where
        F: FnOnce(&Snapshot, u64) -> Result<Vec<EventKind>, RuleError>,
    {
        let io_err = |source: std::io::Error| LogError::Io {
            path: self.path.clone(),
            source,
        };
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(&self.path)
            .map_err(io_err)?;
        // Every way out of here, `?` included, releases the lock through the
        // guard; the success path releases it by hand to report a failure.
        let held = Exclusive::take(&file, &self.path)?;

        // The cache's own lock is taken only for the catch-up, never across
        // the build or the write, so a reader in this process is not held up
        // by a writer's fsync.
        let snapshot = {
            let entry = cache_entry(&self.path);
            let mut cached = lock_entry(&entry);
            catch_up(&mut cached, &file, &self.path)?
        };
        // One instant for the check and for the stamp, so a rule that reads the
        // clock (an ask's expiry) judges exactly the time the event records.
        let now_ms = clock.now_ms();
        let kinds = match build(&snapshot, now_ms) {
            Ok(kinds) => kinds,
            Err(refused) => return Ok(Err(refused)),
        };
        if kinds.is_empty() {
            held.release()?;
            return Ok(Ok(Vec::new()));
        }
        // A crash can leave a partial line behind. Reads skip it, but an append
        // would glue the new event onto it, so cut it off before writing.
        repair_torn_tail(&file, &self.path)?;
        let mut seq = snapshot.next_seq();
        let mut events = Vec::with_capacity(kinds.len());
        for kind in kinds {
            events.push(Event {
                seq,
                at_ms: now_ms,
                actor: actor.clone(),
                kind,
            });
            seq = seq.saturating_add(1);
        }
        let mut lines = Vec::new();
        for event in &events {
            serde_json::to_writer(&mut lines, event)?;
            lines.push(b'\n');
        }
        let before = file.metadata().map_err(io_err)?.len();
        let written = (&file)
            .write_all(&lines)
            .and_then(|()| (&file).flush())
            .and_then(|()| {
                // A progress line is the one event a crash may lose: the next
                // synced write flushes it anyway, and a quarter of a run's events
                // are these.
                if events
                    .iter()
                    .all(|event| matches!(event.kind, EventKind::TaskStatus { .. }))
                {
                    Ok(())
                } else {
                    file.sync_data()
                }
            });
        if let Err(source) = written {
            // All or none: whatever part of the batch reached the file is cut
            // back off, so no reader folds half a decision.
            let _ = file.set_len(before);
            return Err(io_err(source));
        }
        held.release()?;

        self.next_seq = seq;
        Ok(Ok(events))
    }

    /// Read and validate every event in the log at `path`.
    ///
    /// Every complete line must parse and carry the next `seq`; a final line
    /// with no trailing newline is treated as a torn write and skipped, with
    /// [`ReadOutcome::truncated_tail`] set, whether or not it parses. This reads
    /// the whole file every time; [`EventLog::load`] is the incremental read.
    pub fn read_all(path: &Path) -> Result<ReadOutcome, LogError> {
        let file = File::open(path).map_err(|source| LogError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        read_locked(&file, path)
    }
}

/// The `seq` of the last complete line of the log at `path`, or 0 when it has
/// none.
///
/// Only that line is read, and only its `seq` is parsed: for a watermark that
/// does not need the log validated or folded.
pub fn last_seq(path: &Path) -> Result<u64, LogError> {
    #[derive(Deserialize)]
    struct SeqOnly {
        seq: u64,
    }
    let file = File::open(path).map_err(|source| LogError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let io_err = |source: std::io::Error| LogError::Io {
        path: path.to_path_buf(),
        source,
    };
    let len = file.metadata().map_err(io_err)?.len();
    let Some(end) = last_newline_before(&file, len, path)? else {
        return Ok(0);
    };
    let start = match last_newline_before(&file, end, path)? {
        Some(previous) => previous.saturating_add(1),
        None => 0,
    };
    let line = bytes_at(&file, start, end.saturating_sub(start), path)?;
    let parsed: SeqOnly =
        serde_json::from_slice(&line).map_err(|source| LogError::Corrupt { line: 0, source })?;
    Ok(parsed.seq)
}

/// The single event of a one-event append.
fn one_event(events: Vec<Event>) -> Result<Event, LogError> {
    events.into_iter().next().ok_or_else(|| LogError::Io {
        path: PathBuf::new(),
        source: std::io::Error::other("an append wrote no event"),
    })
}

/// How long a writer waits for the log's exclusive lock before giving up.
const LOG_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The log's exclusive lock, released when dropped.
struct Exclusive<'a> {
    file: &'a File,
    path: &'a Path,
    held: bool,
}

impl<'a> Exclusive<'a> {
    /// Waits for and takes the lock on `file`.
    fn take(file: &'a File, path: &'a Path) -> Result<Self, LogError> {
        // Bounded: a holder that hangs must fail one append, not freeze every
        // writer (and the service's pass) with no message.
        let deadline = std::time::Instant::now() + LOG_LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::Error(source)) => {
                    return Err(LogError::Io {
                        path: path.to_path_buf(),
                        source,
                    });
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(LogError::Io {
                            path: path.to_path_buf(),
                            source: std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "timed out waiting for the log's lock",
                            ),
                        });
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
        Ok(Self {
            file,
            path,
            held: true,
        })
    }

    /// Releases the lock, reporting a failure to.
    fn release(mut self) -> Result<(), LogError> {
        self.held = false;
        self.file.unlock().map_err(|source| LogError::Io {
            path: self.path.to_path_buf(),
            source,
        })
    }
}

impl Drop for Exclusive<'_> {
    fn drop(&mut self) {
        if self.held {
            // Closing the file would release it too; this keeps every path the
            // same and the release independent of when the file is dropped.
            let _ = self.file.unlock();
        }
    }
}

/// What this process has read of one log.
#[derive(Debug, Default)]
struct Cached {
    /// The file's identity (device and inode) when it was read.
    id: Option<(u64, u64)>,
    /// How many bytes have been read and folded: always a line boundary.
    offset: u64,
    /// The first line, newline included.
    head: Vec<u8>,
    /// The last line folded, newline included.
    tail: Vec<u8>,
    /// What has been read so far.
    snapshot: Snapshot,
}

/// The cache entry for `path`, created empty on first use.
fn cache_entry(path: &Path) -> Arc<Mutex<Cached>> {
    type Cache = Mutex<HashMap<PathBuf, Arc<Mutex<Cached>>>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let mut map = match cache.lock() {
        Ok(map) => map,
        Err(poisoned) => poisoned.into_inner(),
    };
    // A service watches a handful of repositories; this only bounds a process
    // that has been pointed at very many.
    if map.len() >= 64 && !map.contains_key(path) {
        map.clear();
    }
    map.entry(path.to_path_buf()).or_default().clone()
}

/// Locks one cache entry; a panic mid-update leaves it empty, never half-read.
fn lock_entry(entry: &Mutex<Cached>) -> MutexGuard<'_, Cached> {
    match entry.lock() {
        Ok(cached) => cached,
        Err(poisoned) => {
            let mut cached = poisoned.into_inner();
            *cached = Cached::default();
            cached
        }
    }
}

/// The file's device and inode, where the platform has them.
fn file_id(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// Brings `cached` up to the end of `file`'s last complete line and returns it.
///
/// What was read before is kept only when the file is provably the one it was
/// read from: the same identity, no shorter, and the same first and last folded
/// lines where they were. Otherwise the log is read from the start. On an
/// error nothing new is kept, so the next call reports the same error.
fn catch_up(cached: &mut Cached, file: &File, path: &Path) -> Result<Snapshot, LogError> {
    let io_err = |source: std::io::Error| LogError::Io {
        path: path.to_path_buf(),
        source,
    };
    let meta = file.metadata().map_err(io_err)?;
    let len = meta.len();
    let id = file_id(&meta);
    let same_file = cached.offset > 0
        && cached.id == id
        && len >= cached.offset
        && bytes_at(file, 0, cached.head.len() as u64, path)? == cached.head
        && bytes_at(
            file,
            cached.offset.saturating_sub(cached.tail.len() as u64),
            cached.tail.len() as u64,
            path,
        )? == cached.tail;
    if !same_file {
        *cached = Cached {
            id,
            ..Cached::default()
        };
    }

    let mut reader = file;
    reader
        .seek(SeekFrom::Start(cached.offset))
        .map_err(io_err)?;
    let mut fresh = Vec::new();
    reader.read_to_end(&mut fresh).map_err(io_err)?;
    let complete = fresh
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index.saturating_add(1));
    let truncated_tail = complete < fresh.len();

    let before = cached.snapshot.events.len();
    let mut parsed = Vec::new();
    let mut first: Option<&[u8]> = None;
    let mut last: &[u8] = &[];
    for raw in fresh
        .get(..complete)
        .unwrap_or(&[])
        .split_inclusive(|byte| *byte == b'\n')
    {
        let line = before.saturating_add(parsed.len()).saturating_add(1);
        let text = raw.get(..raw.len().saturating_sub(1)).unwrap_or(&[]);
        let event = parse_line(text, line)?;
        let expected = u64::try_from(line).unwrap_or(u64::MAX);
        if event.seq != expected {
            return Err(LogError::BadSequence {
                line,
                expected,
                found: event.seq,
            });
        }
        first.get_or_insert(raw);
        last = raw;
        parsed.push(event);
    }

    if !parsed.is_empty() {
        if cached.offset == 0
            && let Some(first) = first
        {
            cached.head = first.to_vec();
        }
        cached.tail = last.to_vec();
        cached.offset = cached.offset.saturating_add(complete as u64);
        let snapshot = &mut cached.snapshot;
        let state = Arc::make_mut(&mut snapshot.state);
        let events = Arc::make_mut(&mut snapshot.events);
        events.reserve(parsed.len());
        for event in parsed {
            if let Err(refused) = state.apply(&event) {
                // Nothing was changed by the refused event; its place in the
                // sequence is still taken.
                state.last_seq = event.seq;
                snapshot.skipped.push((event.seq, refused));
            }
            events.push(Arc::new(event));
        }
    }
    cached.snapshot.truncated_tail = truncated_tail;
    Ok(cached.snapshot.clone())
}

/// `count` bytes of `file` from `start`; fewer when the file ends first.
fn bytes_at(file: &File, start: u64, count: u64, path: &Path) -> Result<Vec<u8>, LogError> {
    let mut reader = file;
    reader
        .seek(SeekFrom::Start(start))
        .map_err(|source| LogError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    let mut out = Vec::new();
    reader
        .take(count)
        .read_to_end(&mut out)
        .map_err(|source| LogError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    Ok(out)
}

/// The offset of the last `\n` before `end`, if there is one.
fn last_newline_before(file: &File, end: u64, path: &Path) -> Result<Option<u64>, LogError> {
    let io_err = |source: std::io::Error| LogError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut reader = file;
    let mut chunk = [0u8; 4096];
    let mut end = end;
    while end > 0 {
        let take = usize::try_from(end.min(4096)).unwrap_or(4096);
        let start = end.saturating_sub(take as u64);
        reader.seek(SeekFrom::Start(start)).map_err(io_err)?;
        let window = chunk.get_mut(..take).unwrap_or(&mut []);
        reader.read_exact(window).map_err(io_err)?;
        if let Some(index) = window.iter().rposition(|byte| *byte == b'\n') {
            return Ok(Some(start.saturating_add(index as u64)));
        }
        end = start;
    }
    Ok(None)
}

/// One complete line as an event.
///
/// A line that is valid JSON with the event's envelope but a `kind` this build
/// does not know is a newer build's event: it is kept as
/// [`EventKind::Unknown`] rather than refused, so the fold can skip it. Any
/// other line that does not parse is corrupt.
fn parse_line(text: &[u8], line: usize) -> Result<Event, LogError> {
    #[derive(Deserialize)]
    struct Envelope {
        seq: u64,
        at_ms: u64,
        actor: Actor,
        kind: String,
    }
    match serde_json::from_slice::<Event>(text) {
        Ok(event) => Ok(event),
        Err(source) => match serde_json::from_slice::<Envelope>(text) {
            Ok(envelope) if !crate::event::is_known_kind(&envelope.kind) => Ok(Event {
                seq: envelope.seq,
                at_ms: envelope.at_ms,
                actor: envelope.actor,
                kind: EventKind::Unknown {
                    name: envelope.kind,
                },
            }),
            // A known kind carrying a value this build does not know (a new
            // enum case in a field) is a newer build's event as well.
            Ok(envelope) if source.to_string().contains("unknown variant") => Ok(Event {
                seq: envelope.seq,
                at_ms: envelope.at_ms,
                actor: envelope.actor,
                kind: EventKind::Unknown {
                    name: envelope.kind,
                },
            }),
            _ => Err(LogError::Corrupt { line, source }),
        },
    }
}

/// Create the log file if it does not exist yet, without truncating it.
fn ensure_file(path: &Path) -> Result<(), LogError> {
    OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)
        .map(|_| ())
        .map_err(|source| LogError::Io {
            path: path.to_path_buf(),
            source,
        })
}

/// Drop any bytes after the final `\n` so the next append starts a clean line.
///
/// Only bytes after the last newline are ever dropped, so no complete line is
/// lost, and the cut is synced before the caller writes.
fn repair_torn_tail(file: &File, path: &Path) -> Result<(), LogError> {
    let io_err = |source: std::io::Error| LogError::Io {
        path: path.to_path_buf(),
        source,
    };
    let len = file.metadata().map_err(io_err)?.len();
    if len == 0 {
        return Ok(());
    }
    let keep = last_newline_before(file, len, path)?.map_or(0, |index| index.saturating_add(1));
    if keep == len {
        return Ok(());
    }
    file.set_len(keep).map_err(io_err)?;
    file.sync_all().map_err(io_err)
}

/// Parse and validate the whole stream behind `file`.
fn read_locked(file: &File, path: &Path) -> Result<ReadOutcome, LogError> {
    let mut reader = BufReader::new(file);
    let mut events: Vec<Event> = Vec::new();
    let mut truncated_tail = false;
    let mut line_no = 0usize;
    let mut buf: Vec<u8> = Vec::new();

    loop {
        buf.clear();
        let read = reader
            .read_until(b'\n', &mut buf)
            .map_err(|source| LogError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        if read == 0 {
            break;
        }
        line_no = line_no.saturating_add(1);
        if buf.last() != Some(&b'\n') {
            // Only a `\n`-terminated line is an event, so whatever trails the
            // last newline is a torn write from a crash, whether or not it
            // happens to parse. It was not appended, so it is skipped.
            truncated_tail = true;
            break;
        }
        let text: &[u8] = buf.get(..buf.len().saturating_sub(1)).unwrap_or(&[]);
        let event = parse_line(text, line_no)?;
        let expected = u64::try_from(events.len())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        if event.seq != expected {
            return Err(LogError::BadSequence {
                line: line_no,
                expected,
                found: event.seq,
            });
        }
        events.push(event);
    }

    Ok(ReadOutcome {
        events,
        truncated_tail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::ReportStatus;

    /// A clock that always answers the same time.
    struct FixedClock(u64);

    impl Clock for FixedClock {
        fn now_ms(&self) -> u64 {
            self.0
        }
    }

    fn started() -> EventKind {
        EventKind::RunStarted {
            run_id: "run-1".to_string(),
            repo: "/tmp/repo".to_string(),
            base_branch: "main".to_string(),
            integration_branch: "integration/m1".to_string(),
        }
    }

    fn reported() -> EventKind {
        EventKind::Reported {
            task: "M1.1".to_string(),
            attempt: 1,
            status: ReportStatus::Completed,
            summary: "done".to_string(),
            tests: vec!["cargo test".to_string()],
            checks: Vec::new(),
            changed_paths: vec![],
            commit: None,
            skills_used: vec![],
            proofs: Vec::new(),
        }
    }

    fn finished() -> EventKind {
        EventKind::RunFinished {
            abandoned: Vec::new(),
        }
    }

    fn open_log(dir: &Path) -> EventLog {
        match EventLog::open(&dir.join(".shprd/events.jsonl")) {
            Ok(log) => log,
            Err(err) => panic!("open failed: {err}"),
        }
    }

    fn append(log: &mut EventLog, kind: EventKind) -> Event {
        match log.append(Actor::Engine, kind, &FixedClock(1_700_000_000_000)) {
            Ok(event) => event,
            Err(err) => panic!("append failed: {err}"),
        }
    }

    fn read_all(log: &EventLog) -> ReadOutcome {
        match EventLog::read_all(log.path()) {
            Ok(outcome) => outcome,
            Err(err) => panic!("read_all failed: {err}"),
        }
    }

    fn write_raw(path: &Path, text: &str) {
        if let Err(err) = std::fs::write(path, text) {
            panic!("write failed: {err}");
        }
    }

    fn line_of(event: &Event) -> String {
        match serde_json::to_string(event) {
            Ok(text) => text,
            Err(err) => panic!("serialize failed: {err}"),
        }
    }

    #[test]
    fn append_three_reopen_and_continue() {
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("tempdir: {err}"),
        };
        let path = dir.path().join(".shprd/events.jsonl");

        let mut log = open_log(dir.path());
        assert_eq!(log.next_seq(), 1, "a fresh log starts at seq 1");
        assert!(path.exists(), "open creates the file and its parents");

        let first = append(&mut log, started());
        let second = append(&mut log, reported());
        let third = append(&mut log, finished());
        assert_eq!(
            (first.seq, second.seq, third.seq),
            (1, 2, 3),
            "seq starts at 1 and increases by one"
        );
        assert_eq!(first.at_ms, 1_700_000_000_000);
        assert_eq!(first.actor, Actor::Engine);
        assert_eq!(log.next_seq(), 4);
        drop(log);

        let outcome = match EventLog::read_all(&path) {
            Ok(outcome) => outcome,
            Err(err) => panic!("read_all failed: {err}"),
        };
        assert!(!outcome.truncated_tail);
        assert_eq!(outcome.events, vec![first.clone(), second, third]);
        assert_eq!(
            outcome.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );

        let mut reopened = match EventLog::open(&path) {
            Ok(log) => log,
            Err(err) => panic!("reopen failed: {err}"),
        };
        assert_eq!(reopened.next_seq(), 4, "reopen resumes after the last seq");
        let fourth = append(&mut reopened, finished());
        assert_eq!(fourth.seq, 4, "the next append continues the log");
    }

    #[test]
    fn two_checked_appends_of_the_same_event_leave_one() {
        // What a check-then-append can lose: two writers (here two handles, as
        // two processes would) fold the same state, both pass the rules, and
        // both write an event only one of which is allowed — a log that no
        // reader can fold. Holding the lock across the check makes the second
        // fold the first's event and be refused.
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("tempdir: {err}"),
        };
        let path = dir.path().join(".shprd/events.jsonl");
        let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut writers = Vec::new();
        for _ in 0..2 {
            let path = path.clone();
            let gate = gate.clone();
            writers.push(std::thread::spawn(move || {
                let mut log = match EventLog::open(&path) {
                    Ok(log) => log,
                    Err(err) => panic!("open failed: {err}"),
                };
                gate.wait();
                let outcome = log.append_checked(
                    Actor::Engine,
                    started(),
                    &FixedClock(1_700_000_000_000),
                    |snapshot, _now| {
                        if snapshot
                            .events()
                            .iter()
                            .any(|event| matches!(&event.kind, EventKind::RunStarted { .. }))
                        {
                            return Err(RuleError::RunAlreadyStarted);
                        }
                        Ok(())
                    },
                );
                match outcome {
                    Ok(_) => true,
                    Err(AppendError::Refused(RuleError::RunAlreadyStarted)) => false,
                    Err(err) => panic!("an append failed for another reason: {err}"),
                }
            }));
        }
        let wins = writers
            .into_iter()
            .map(|writer| match writer.join() {
                Ok(won) => won,
                Err(_) => panic!("a writer panicked"),
            })
            .filter(|won| *won)
            .count();
        assert_eq!(wins, 1, "exactly one checked writer wins");

        let log = match EventLog::open(&path) {
            Ok(log) => log,
            Err(err) => panic!("reopen failed: {err}"),
        };
        let outcome = read_all(&log);
        assert_eq!(outcome.events.len(), 1, "the refused event was not written");
        assert_eq!(outcome.events[0].seq, 1);
        drop(log);
    }

    #[test]
    fn one_json_line_per_event() {
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("tempdir: {err}"),
        };
        let mut log = open_log(dir.path());
        append(&mut log, started());
        append(&mut log, reported());

        let text = match std::fs::read_to_string(log.path()) {
            Ok(text) => text,
            Err(err) => panic!("read failed: {err}"),
        };
        assert!(text.ends_with('\n'), "every line is newline-terminated");
        assert_eq!(text.lines().count(), 2, "{text}");
        for line in text.lines() {
            assert!(line.contains("\"kind\":\""), "kind present in {line}");
            if let Err(err) = serde_json::from_str::<Event>(line) {
                panic!("line did not parse: {err}\n{line}");
            }
        }
    }

    #[test]
    fn torn_tail_is_skipped() {
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("tempdir: {err}"),
        };
        let mut log = open_log(dir.path());
        let first = append(&mut log, started());
        let second = append(&mut log, finished());

        let mut text = match std::fs::read_to_string(log.path()) {
            Ok(text) => text,
            Err(err) => panic!("read failed: {err}"),
        };
        text.push_str("{\"seq\":3,\"at_ms\":17,\"actor\":{\"type\":\"eng");
        write_raw(log.path(), &text);

        let outcome = read_all(&log);
        assert!(outcome.truncated_tail, "torn tail must be flagged");
        assert_eq!(outcome.events, vec![first, second]);

        let mut reopened = match EventLog::open(log.path()) {
            Ok(log) => log,
            Err(err) => panic!("reopen failed: {err}"),
        };
        let third = append(&mut reopened, finished());
        assert_eq!(third.seq, 3, "the torn tail did not consume a seq");
    }

    #[test]
    fn append_repairs_a_torn_tail_first() {
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("tempdir: {err}"),
        };
        let mut log = open_log(dir.path());
        let first = append(&mut log, started());
        let second = append(&mut log, finished());

        let mut text = match std::fs::read_to_string(log.path()) {
            Ok(text) => text,
            Err(err) => panic!("read failed: {err}"),
        };
        text.push_str("{\"seq\":3,\"at_ms\":17,\"actor\":{\"type\":\"eng");
        write_raw(log.path(), &text);

        let third = append(&mut log, finished());
        assert_eq!(third.seq, 3, "the torn tail did not consume a seq");
        let after = match std::fs::read_to_string(log.path()) {
            Ok(text) => text,
            Err(err) => panic!("read failed: {err}"),
        };
        assert!(after.ends_with('\n'), "the log ends on a line boundary");
        for line in after.lines() {
            if let Err(err) = serde_json::from_str::<Event>(line) {
                panic!("corrupt line: {err}\n{line}");
            }
        }

        let outcome = read_all(&log);
        assert!(!outcome.truncated_tail, "the torn tail was repaired");
        assert_eq!(
            outcome.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(outcome.events, vec![first, second, third]);
    }

    #[test]
    fn complete_json_without_a_newline_is_still_torn() {
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("tempdir: {err}"),
        };
        let mut log = open_log(dir.path());
        let first = append(&mut log, started());
        let second = append(&mut log, finished());

        let pending = Event {
            seq: 3,
            at_ms: 17,
            actor: Actor::Human,
            kind: finished(),
        };
        let mut text = match std::fs::read_to_string(log.path()) {
            Ok(text) => text,
            Err(err) => panic!("read failed: {err}"),
        };
        text.push_str(&line_of(&pending));
        write_raw(log.path(), &text);

        let outcome = read_all(&log);
        assert!(
            outcome.truncated_tail,
            "an unterminated line is torn even when it parses"
        );
        assert_eq!(outcome.events, vec![first, second]);

        let next = append(&mut log, finished());
        assert_eq!(next.seq, 3, "the torn tail did not consume a seq");
        assert_eq!(read_all(&log).events.len(), 3, "the tail was dropped");
    }

    #[test]
    fn corrupt_middle_line_is_an_error() {
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("tempdir: {err}"),
        };
        let mut log = open_log(dir.path());
        let first = append(&mut log, started());
        append(&mut log, finished());

        let text = format!("{}\nnot json\n{}\n", line_of(&first), line_of(&first));
        write_raw(log.path(), &text);

        match EventLog::read_all(log.path()) {
            Err(LogError::Corrupt { line, .. }) => assert_eq!(line, 2),
            other => panic!("expected Corrupt at line 2, got {other:?}"),
        }
    }

    #[test]
    fn sequence_gap_is_an_error() {
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("tempdir: {err}"),
        };
        let path = dir.path().join(".shprd/events.jsonl");
        let mut log = open_log(dir.path());
        let first = append(&mut log, started());
        assert_eq!(first.seq, 1);

        let gap = line_of(&Event {
            seq: 3,
            at_ms: 1,
            actor: Actor::Human,
            kind: finished(),
        });
        write_raw(&path, &format!("{}\n{}\n", line_of(&first), gap));

        match EventLog::read_all(&path) {
            Err(LogError::BadSequence {
                line,
                expected,
                found,
            }) => {
                assert_eq!((line, expected, found), (2, 2, 3));
            }
            other => panic!("expected BadSequence, got {other:?}"),
        }
    }

    #[test]
    fn system_clock_is_monotonic_enough() {
        let clock = SystemClock;
        let first = clock.now_ms();
        assert!(
            first > 1_600_000_000_000,
            "clock looks like unix ms: {first}"
        );
        assert!(clock.now_ms() >= first);
    }

    fn tempdir() -> tempfile::TempDir {
        match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("tempdir: {err}"),
        }
    }

    fn load(path: &Path) -> Snapshot {
        match EventLog::load(path) {
            Ok(snapshot) => snapshot,
            Err(err) => panic!("load failed: {err}"),
        }
    }

    fn task_added(id: &str) -> EventKind {
        EventKind::TaskAdded {
            task: id.to_string(),
            title: "shprd test".to_string(),
            scope: Vec::new(),
            acceptance: vec!["works in 2099".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        }
    }

    fn status(id: &str, n: usize) -> EventKind {
        EventKind::TaskStatus {
            task: id.to_string(),
            message: format!("step {n}"),
            progress: None,
        }
    }

    fn folded(snapshot: &Snapshot) -> RunState {
        match snapshot.state() {
            Ok(state) => RunState::clone(state),
            Err(err) => panic!("the log does not fold: {err}"),
        }
    }

    #[test]
    fn an_incremental_load_is_the_full_fold_at_every_length() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        let path = log.path().to_path_buf();
        append(&mut log, started());
        append(&mut log, task_added("T1"));
        for n in 0..12 {
            let kind = match n % 3 {
                0 => task_added(&format!("T{}", n + 2)),
                _ => status("T1", n),
            };
            append(&mut log, kind);
            let snapshot = load(&path);
            let full = read_all(&log);
            assert_eq!(
                snapshot
                    .events()
                    .iter()
                    .map(|e| (**e).clone())
                    .collect::<Vec<_>>(),
                full.events
            );
            let expected = match RunState::fold(&full.events) {
                Ok(state) => state,
                Err(err) => panic!("fold: {err}"),
            };
            assert_eq!(folded(&snapshot), expected);
            assert_eq!(snapshot.next_seq(), log.next_seq());
        }
    }

    #[test]
    fn a_refused_event_is_skipped_and_later_reads_still_fold() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        append(&mut log, started());
        append(&mut log, started());
        let first = load(log.path());
        assert!(first.state().is_ok());
        assert!(matches!(
            first.skipped(),
            [(2, RuleError::RunAlreadyStarted)]
        ));
        append(&mut log, task_added("T1"));
        let second = load(log.path());
        assert_eq!(second.events().len(), 3, "the events still read");
        assert!(folded(&second).tasks.contains_key("T1"));
        assert_eq!(folded(&second).last_seq, 3);
        assert_eq!(second.skipped().len(), 1);
    }

    #[test]
    fn a_new_enum_value_inside_a_known_kind_is_skipped_not_corrupt() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        append(&mut log, started());
        append(&mut log, task_added("T1"));
        let reported = Event {
            seq: 3,
            at_ms: 4_070_908_800_000,
            actor: Actor::Engine,
            kind: reported(),
        };
        let line = line_of(&reported);
        let mut value: serde_json::Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(err) => panic!("parse: {err}"),
        };
        value["status"] = serde_json::json!("from_a_newer_build");
        let mut text = match std::fs::read_to_string(log.path()) {
            Ok(text) => text,
            Err(err) => panic!("read failed: {err}"),
        };
        text.push_str(&format!("{value}\n"));
        write_raw(log.path(), &text);
        let snapshot = load(log.path());
        assert_eq!(snapshot.events().len(), 3);
        assert!(matches!(
            snapshot.events()[2].kind,
            EventKind::Unknown { .. }
        ));
        // A body that is simply broken stays corrupt.
        value["status"] = serde_json::json!(5);
        text.push_str(&format!("{value}\n"));
        write_raw(log.path(), &text);
        assert!(matches!(
            EventLog::load(log.path()),
            Err(LogError::Corrupt { .. })
        ));
    }

    /// NC15: a new event while an older snapshot is alive must not copy the
    /// events already held; they are shared, only the pointers are copied.
    #[test]
    fn an_append_shares_the_events_an_older_snapshot_holds() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        append(&mut log, started());
        append(&mut log, finished());
        let older = load(log.path());
        append(&mut log, status("T1", 1));
        let newer = load(log.path());
        assert_eq!(older.events().len(), 2);
        assert_eq!(newer.events().len(), 3);
        for index in 0..2 {
            assert!(
                std::sync::Arc::ptr_eq(&older.events()[index], &newer.events()[index]),
                "event {index} was deep-copied"
            );
        }
    }

    /// NS30: an append while an older snapshot is alive copies only the task
    /// it changes; the other tasks are shared with that snapshot.
    #[test]
    fn an_append_shares_the_tasks_an_older_snapshot_holds() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        append(&mut log, started());
        append(&mut log, task_added("T1"));
        append(&mut log, task_added("T2"));
        let older = load(log.path());
        append(&mut log, status("T1", 1));
        let newer = load(log.path());
        let (old_state, new_state) = (
            older.state().unwrap_or_else(|err| panic!("{err}")),
            newer.state().unwrap_or_else(|err| panic!("{err}")),
        );
        assert!(
            std::sync::Arc::ptr_eq(&old_state.tasks["T2"], &new_state.tasks["T2"]),
            "an untouched task was deep-copied by the append"
        );
        assert!(old_state.tasks["T1"].last_status.is_none());
        assert!(new_state.tasks["T1"].last_status.is_some());
    }

    /// NC15: the run state's own collections (escalations, asks, resources)
    /// are shared with an older snapshot by an append that does not touch them.
    /// Before, the `Arc::make_mut` on the state deep-copied every one of them
    /// (200 escalation records an append); now it bumps three reference counts.
    #[test]
    fn an_append_shares_the_run_collections_an_older_snapshot_holds() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        append(&mut log, started());
        append(&mut log, task_added("T1"));
        for n in 0..200 {
            append(
                &mut log,
                EventKind::Escalated {
                    task: None,
                    body: format!("need {n}"),
                    default_action: "wait".to_string(),
                },
            );
        }
        let older = load(log.path());
        append(&mut log, status("T1", 1));
        let newer = load(log.path());
        let (old_state, new_state) = (
            older.state().unwrap_or_else(|err| panic!("{err}")),
            newer.state().unwrap_or_else(|err| panic!("{err}")),
        );
        assert_eq!(new_state.escalations.len(), 200);
        assert!(
            std::sync::Arc::ptr_eq(&old_state.escalations, &new_state.escalations),
            "200 escalations were deep-copied by an append that did not touch them"
        );
        assert!(std::sync::Arc::ptr_eq(&old_state.asks, &new_state.asks));
        assert!(std::sync::Arc::ptr_eq(
            &old_state.resources,
            &new_state.resources
        ));
        // An append that does add one copies for change, and the old snapshot
        // keeps what it had.
        append(
            &mut log,
            EventKind::Escalated {
                task: None,
                body: "one more".to_string(),
                default_action: "wait".to_string(),
            },
        );
        let latest = load(log.path());
        let latest_state = latest.state().unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(latest_state.escalations.len(), 201);
        assert_eq!(new_state.escalations.len(), 200);
    }

    #[test]
    fn a_log_rewritten_in_place_is_read_again_from_the_start() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        let first = append(&mut log, started());
        append(&mut log, finished());
        assert_eq!(load(log.path()).events().len(), 2);

        // Same first line, a different body and the same length or longer: the
        // cached offset must not be trusted.
        let text = format!("{}\nnot json\n{}\n", line_of(&first), line_of(&first));
        write_raw(log.path(), &text);
        match EventLog::load(log.path()) {
            Err(LogError::Corrupt { line, .. }) => assert_eq!(line, 2),
            other => panic!("expected Corrupt at line 2, got {other:?}"),
        }

        // A new log in place of an archived one reads as itself.
        let archived = dir.path().join("archived.jsonl");
        if let Err(err) = std::fs::rename(log.path(), &archived) {
            panic!("rename: {err}");
        }
        let mut fresh = open_log(dir.path());
        assert_eq!(fresh.next_seq(), 1);
        append(&mut fresh, started());
        let snapshot = load(fresh.path());
        assert_eq!(snapshot.events().len(), 1);
        assert!(folded(&snapshot).run.is_some());
    }

    #[test]
    fn a_torn_tail_is_not_read_until_it_is_whole() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        append(&mut log, started());
        let pending = Event {
            seq: 2,
            at_ms: 17,
            actor: Actor::Human,
            kind: task_added("T1"),
        };
        let line = line_of(&pending);
        let (head, rest) = line.split_at(10);
        let mut text = match std::fs::read_to_string(log.path()) {
            Ok(text) => text,
            Err(err) => panic!("read failed: {err}"),
        };
        text.push_str(head);
        write_raw(log.path(), &text);
        let torn = load(log.path());
        assert!(torn.truncated_tail());
        assert_eq!(torn.events().len(), 1);

        // The writer finishes its line: the next load reads it whole.
        text.push_str(rest);
        text.push('\n');
        write_raw(log.path(), &text);
        let whole = load(log.path());
        assert!(!whole.truncated_tail());
        assert_eq!(whole.events().len(), 2);
        assert!(folded(&whole).tasks.contains_key("T1"));
    }

    #[test]
    fn an_event_of_an_unknown_kind_is_kept_opaque_and_skipped() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        append(&mut log, started());
        let mut text = match std::fs::read_to_string(log.path()) {
            Ok(text) => text,
            Err(err) => panic!("read failed: {err}"),
        };
        text.push_str(
            "{\"seq\":2,\"at_ms\":4070908800000,\"actor\":{\"type\":\"engine\"},\"kind\":\"from_a_newer_build\",\"what\":1}\n",
        );
        write_raw(log.path(), &text);

        let outcome = read_all(&log);
        assert_eq!(outcome.events.len(), 2);
        assert!(matches!(
            &outcome.events[1].kind,
            EventKind::Unknown { name } if name == "from_a_newer_build"
        ));
        let snapshot = load(log.path());
        let state = folded(&snapshot);
        assert_eq!(state.skipped, vec![(2, "from_a_newer_build".to_string())]);
        assert_eq!(state.last_seq, 2);

        // The next event continues after it.
        let next = append(&mut log, task_added("T1"));
        assert_eq!(next.seq, 3);
        assert!(folded(&load(log.path())).tasks.contains_key("T1"));

        // A known kind with a broken body is still corrupt, and so is a line
        // that is not JSON at all.
        let broken = format!(
            "{text}{}\n{{\"seq\":4,\"at_ms\":1,\"actor\":{{\"type\":\"engine\"}},\"kind\":\"task_added\"}}\n",
            line_of(&next)
        );
        write_raw(log.path(), &broken);
        assert!(matches!(
            EventLog::read_all(log.path()),
            Err(LogError::Corrupt { line: 4, .. })
        ));
    }

    #[test]
    fn a_batch_is_written_whole_or_not_at_all() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        append(&mut log, started());
        let clock = FixedClock(4_070_908_800_000);

        // The second event is refused against the state the first leaves, so
        // neither is written.
        let refused = log.append_ruled(
            Actor::Human,
            vec![task_added("T1"), task_added("T1")],
            &clock,
        );
        assert!(matches!(
            refused,
            Err(AppendError::Refused(RuleError::DuplicateTask { .. }))
        ));
        assert_eq!(read_all(&log).events.len(), 1);

        let written = match log.append_ruled(
            Actor::Human,
            vec![task_added("T1"), status("T1", 1)],
            &clock,
        ) {
            Ok(events) => events,
            Err(err) => panic!("batch refused: {err}"),
        };
        assert_eq!(
            written.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert!(written.iter().all(|event| event.at_ms == 4_070_908_800_000));
        assert_eq!(read_all(&log).events.len(), 3);
        assert_eq!(log.next_seq(), 4);
        assert_eq!(load(log.path()).events().len(), 3);
    }

    #[test]
    fn the_check_judges_the_instant_the_event_is_stamped_with() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        let clock = FixedClock(4_070_908_800_123);
        let mut seen = 0;
        let event = match log.append_checked(Actor::Engine, started(), &clock, |_, now_ms| {
            seen = now_ms;
            Ok(())
        }) {
            Ok(event) => event,
            Err(err) => panic!("append failed: {err}"),
        };
        assert_eq!(seen, event.at_ms);
    }

    #[test]
    fn the_last_seq_is_read_from_the_last_complete_line() {
        let dir = tempdir();
        let mut log = open_log(dir.path());
        assert!(matches!(last_seq(log.path()), Ok(0)));
        append(&mut log, started());
        append(&mut log, finished());
        let mut text = match std::fs::read_to_string(log.path()) {
            Ok(text) => text,
            Err(err) => panic!("read failed: {err}"),
        };
        text.push_str("{\"seq\":3,\"at_ms\":17");
        write_raw(log.path(), &text);
        assert!(matches!(last_seq(log.path()), Ok(2)));
    }
}
