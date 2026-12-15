//! The run's event log, as the service reads and appends it.
//!
//! The log and the fold belong to `shprd-core`, and so do the transition rules:
//! this module only points them at a repository, so the service writes exactly
//! what `shprd agent task add` writes and reads exactly what the CLI reads.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use shprd_core::event::{Actor, Event, EventKind};
use shprd_core::log::{AppendError, Clock, EventLog, LogError, Snapshot, SystemClock};
use shprd_core::rules::RuleError;
use shprd_core::state::RunState;

use crate::dto::EventNoticeDto;

/// Where a repository keeps its run log.
pub fn log_path(repo: &Path) -> PathBuf {
    repo.join(".shprd").join("events.jsonl")
}

/// A failure reading or folding the log.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// The log file could not be read.
    #[error(transparent)]
    Log(#[from] LogError),
    /// The log does not fold under the transition rules.
    #[error("the event log does not fold: {0}")]
    Fold(#[from] RuleError),
}

/// A failure appending an event.
#[derive(Debug, thiserror::Error)]
pub enum CommitError {
    /// A transition rule refused the event; nothing was written.
    #[error(transparent)]
    Refused(#[from] RuleError),
    /// The log could not be read.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// The log could not be written.
    #[error(transparent)]
    Log(#[from] LogError),
}

/// What the file looked like the last time it was read.
///
/// A long poll re-reads the log only when this changes, so a client waiting for
/// a change costs a `stat` per tick rather than a parse of the whole log.
pub type Stamp = (u64, Option<SystemTime>);

/// The current stamp of a repository's log, or `None` before the first event.
pub fn stamp(repo: &Path) -> std::io::Result<Option<Stamp>> {
    match std::fs::metadata(log_path(repo)) {
        Ok(meta) => Ok(Some((meta.len(), meta.modified().ok()))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// The events a log was folded from, shared with the process's cache of it.
pub type Events = std::sync::Arc<Vec<std::sync::Arc<Event>>>;

/// A folded state, shared with the process's cache of the log.
///
/// It derefs to [`RunState`]; a caller that changes its copy gets its own
/// ([`std::sync::Arc::make_mut`] or [`RunState::clone`]).
pub type Folded = std::sync::Arc<RunState>;

/// Folds a repository's log, and returns the events it was folded from.
///
/// A repository with no log yet is an empty run, not an error: a service can be
/// started before the first task is added. The read is incremental
/// ([`EventLog::load`]): only what was appended since this process last read
/// the log is parsed and folded, so a pass that reads it ten times pays for the
/// new lines, not ten whole logs.
pub fn load(repo: &Path) -> Result<(Folded, Events), ReadError> {
    let path = log_path(repo);
    if !path.exists() {
        return Ok((Folded::default(), Events::default()));
    }
    let snapshot = EventLog::load(&path)?;
    let state = snapshot.state()?;
    warn_skipped(repo, state);
    Ok((state.clone(), snapshot.events().clone()))
}

/// Says once, per log and per event, that a newer build's events were skipped.
fn warn_skipped(repo: &Path, state: &RunState) {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    let Some(&(newest, _)) = state.skipped.last() else {
        return;
    };
    static WARNED: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
    let Ok(mut warned) = WARNED.get_or_init(Default::default).lock() else {
        return;
    };
    let seen = warned.entry(repo.to_path_buf()).or_insert(0);
    for (seq, kind) in state.skipped.iter().filter(|(seq, _)| *seq > *seen) {
        tracing::warn!(
            seq,
            kind = %kind,
            "the log holds an event a newer shprd wrote; it is skipped"
        );
    }
    *seen = newest;
}

/// The sequence of the log's last event, or 0 before the first.
///
/// Only the last line is read: a watermark needs neither the whole log nor the
/// fold.
pub fn last_seq(repo: &Path) -> Result<u64, ReadError> {
    let path = log_path(repo);
    if !path.exists() {
        return Ok(0);
    }
    Ok(shprd_core::log::last_seq(&path)?)
}

/// The most events one change answer carries.
///
/// Why the cap exists: a client that starts at `since=0` on a long run would
/// otherwise get the whole log in one body. It answers in chunks instead, each
/// naming the sequence it reaches, so the next call carries on from there.
pub const MAX_CHANGE_EVENTS: usize = 200;

/// Every event after `since`, in log order, up to [`MAX_CHANGE_EVENTS`].
///
/// A `since` past the end is an empty answer, not an error: a client that is
/// ahead of the log (a restarted run, a stale file) simply waits. The read is
/// the shared incremental one, and a log that does not fold still answers.
pub fn read_since(repo: &Path, since: u64) -> Result<Vec<Event>, ReadError> {
    let path = log_path(repo);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let snapshot = EventLog::load(&path)?;
    let events = snapshot.events();
    let start = usize::try_from(since)
        .unwrap_or(usize::MAX)
        .min(events.len());
    // `seq` is the 1-based position, so the events after `since` start at it.
    Ok(events
        .get(start..)
        .unwrap_or(&[])
        .iter()
        .filter(|event| event.seq > since)
        .take(MAX_CHANGE_EVENTS)
        .map(|event| (**event).clone())
        .collect())
}

/// Turns events into the notices a change notification carries.
pub fn notices(events: &[Event]) -> Result<Vec<EventNoticeDto>, serde_json::Error> {
    events
        .iter()
        .map(|event| {
            // A newer build's event has no JSON of its own here: its notice
            // names the kind it carried.
            if let EventKind::Unknown { name } = &event.kind {
                return Ok(EventNoticeDto {
                    seq: event.seq,
                    at_ms: event.at_ms,
                    kind: name.clone(),
                    task: None,
                });
            }
            // The event is internally tagged, so its own JSON already names the
            // kind and, on the kinds that have one, the task: no second table of
            // variant names to drift from the log.
            let value = serde_json::to_value(event)?;
            Ok(EventNoticeDto {
                seq: event.seq,
                at_ms: event.at_ms,
                kind: value
                    .get("kind")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                task: value
                    .get("task")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
            })
        })
        .collect()
}

/// Checks `kind` against the folded state, then appends it, all under the
/// log's lock.
///
/// The check and the write used to be separate, so two writers that both saw
/// the same state could both append an event only one of which the rules allow
/// (two `ask_raised` for one ask, for instance), leaving a log that no reader
/// can fold. [`EventLog::append_ruled`] holds the lock across both, so the
/// second writer sees the first's event and is refused. Every writing verb in
/// the CLI goes through the same sequence.
pub fn commit(repo: &Path, actor: &Actor, kind: EventKind) -> Result<Event, CommitError> {
    let mut events = commit_batch(repo, actor, vec![kind])?;
    events.pop().ok_or_else(|| {
        CommitError::Log(LogError::Io {
            path: log_path(repo),
            source: std::io::Error::other("an append wrote no event"),
        })
    })
}

/// Checks `kinds` as one batch (each against the state the ones before it
/// leave) and appends them all, or none, under the log's lock.
///
/// For a decision that is more than one event: a verdict and its card, a failed
/// landing and its card, an archive ref and the branch it archived.
pub fn commit_batch(
    repo: &Path,
    actor: &Actor,
    kinds: Vec<EventKind>,
) -> Result<Vec<Event>, CommitError> {
    let path = log_path(repo);
    // A refused write must leave no log file behind, and opening the log
    // creates it: before the first event the check runs against the empty
    // run first. Once the log exists, the check under the lock is the only one.
    if !path.exists() {
        Snapshot::default().check_batch(actor, &kinds, SystemClock.now_ms())?;
    }
    let mut log = EventLog::open(&path)?;
    log.append_ruled(actor.clone(), kinds, &SystemClock)
        .map_err(|err| commit_error(&path, err))
}

/// Maps an append's failure, telling a log that does not fold from a refusal.
///
/// The rules refuse everything on a log that does not fold, with the rule the
/// log broke: that is the run's fault, not the caller's, so it is a read error
/// rather than a refusal of what the caller asked for.
fn commit_error(path: &Path, err: AppendError) -> CommitError {
    match err {
        AppendError::Refused(refused) => {
            match EventLog::load(path).map(|snapshot| snapshot.state().err()) {
                Ok(Some(broken)) => CommitError::Read(ReadError::Fold(broken)),
                _ => CommitError::Refused(refused),
            }
        }
        AppendError::Log(err) => CommitError::Log(err),
    }
}

/// Appends a `TaskAdded` event, giving it the next free `<PREFIX>-<n>` id when `task`
/// is `None`.
///
/// The id is chosen from the log under its lock, so two adders at once never
/// get the same one. `kind` supplies the other fields; its own `task` is
/// replaced by the assigned id. Anything that is not a `TaskAdded` is refused
/// as a programming error by the caller, not here.
pub fn commit_task_added(
    repo: &Path,
    actor: &Actor,
    task: Option<String>,
    id_prefix: &str,
    kind: EventKind,
    hold: bool,
    mode: shprd_core::event::TaskMode,
) -> Result<Event, CommitError> {
    let prefix = if id_prefix.is_empty() {
        shprd_core::settings::task_id_prefix(None, repo)
    } else {
        id_prefix.to_owned()
    };
    let path = log_path(repo);
    let mut log = EventLog::open(&path)?;
    let check_actor = actor.clone();
    let mut events = log
        .append_batch(actor.clone(), &SystemClock, move |snapshot, now_ms| {
            let mut kind = kind;
            if let EventKind::TaskAdded { task: slot, .. } = &mut kind {
                *slot = task
                    .unwrap_or_else(|| shprd_core::event::next_task_id(snapshot.events(), &prefix));
            }
            let mut kinds = vec![kind];
            if hold && let Some(id) = kinds[0].task() {
                let id = id.to_owned();
                kinds.push(EventKind::TaskHold {
                    task: id,
                    held: true,
                });
            }
            if !mode.changes_code()
                && let Some(id) = kinds[0].task()
            {
                let id = id.to_owned();
                kinds.push(EventKind::TaskModeSet { task: id, mode });
            }
            snapshot.check_batch(&check_actor, &kinds, now_ms)?;
            Ok(kinds)
        })
        .map_err(|err| commit_error(&path, err))?;
    // The batch always holds the `TaskAdded` first.
    Ok(events.remove(0))
}

#[cfg(test)]
mod perf {
    //! Timings of the log's read and write paths on a large synthetic log.
    //!
    //! Ignored: run by hand with
    //! `cargo test -p shprd-server --release ledger::perf -- --ignored --nocapture`.
    //! Every record is fake (a 2099 run named `shprd test`).

    use std::io::Write;
    use std::time::Instant;

    use shprd_core::ask::AskKind;
    use shprd_core::event::{Actor, Event, EventKind, ResourceAction, ResourceKind};

    use super::{commit, load, log_path};

    /// The fixture's clock: 2099-01-01.
    const AT: u64 = 4_070_908_800_000;

    /// A log shaped like a real run: tasks, then a mix in which progress lines
    /// and resource bookkeeping dominate, as they do in M12.
    fn kinds(n: usize) -> Vec<(Actor, EventKind)> {
        let tasks = (n / 25).max(10);
        let mut out = vec![(
            Actor::Human,
            EventKind::RunStarted {
                run_id: "shprd-test-2099".to_string(),
                repo: "/private/tmp/shprd-test".to_string(),
                base_branch: "main".to_string(),
                integration_branch: "integration/shprd-test".to_string(),
            },
        )];
        for t in 0..tasks {
            out.push((
                Actor::Human,
                EventKind::TaskAdded {
                    task: format!("TST-{t}"),
                    title: format!("shprd test task {t}"),
                    scope: vec!["crates/shprd-core".to_string()],
                    acceptance: vec!["it works in 2099".to_string()],
                    tags: Vec::new(),
                    skills: Vec::new(),
                    deps: Vec::new(),
                },
            ));
        }
        let mut i = 0usize;
        while out.len() < n {
            let task = format!("TST-{}", i % tasks);
            let kind = match i % 8 {
                0..=2 => EventKind::TaskStatus {
                    task,
                    message: format!("shprd test step {i}"),
                    progress: Some(u8::try_from(i % 100).unwrap_or(0)),
                },
                3 => EventKind::Resource {
                    action: ResourceAction::Created,
                    kind: ResourceKind::Branch,
                    name: format!("shprd-test/{i}"),
                    task: Some(task),
                },
                4 => EventKind::Resource {
                    action: ResourceAction::Removed,
                    kind: ResourceKind::Branch,
                    name: format!("shprd-test/{}", i - 1),
                    task: Some(task),
                },
                5 => EventKind::Escalated {
                    task: Some(task),
                    body: format!("shprd test card {i}"),
                    default_action: "wait".to_string(),
                },
                6 => EventKind::AskRaised {
                    task,
                    ask: format!("q{i}"),
                    ask_kind: AskKind::Question,
                    text: "shprd test question".to_string(),
                    options: Vec::new(),
                    created_at_ms: AT,
                    expires_at_ms: None,
                },
                _ => EventKind::AskAnswered {
                    task: format!("TST-{}", (i - 1) % tasks),
                    ask: format!("q{}", i - 1),
                    answer: "yes".to_string(),
                },
            };
            out.push((Actor::Engine, kind));
            i += 1;
        }
        out
    }

    fn fixture(dir: &std::path::Path, n: usize) -> std::io::Result<()> {
        let path = log_path(dir);
        std::fs::create_dir_all(path.parent().unwrap_or(dir))?;
        let mut file = std::io::BufWriter::new(std::fs::File::create(&path)?);
        for (index, (actor, kind)) in kinds(n).into_iter().enumerate() {
            let event = Event {
                seq: index as u64 + 1,
                at_ms: AT + index as u64,
                actor,
                kind,
            };
            serde_json::to_writer(&mut file, &event)?;
            file.write_all(b"\n")?;
        }
        file.flush()
    }

    #[test]
    #[ignore = "timing, run by hand"]
    fn load_and_commit_timings() -> Result<(), Box<dyn std::error::Error>> {
        for n in [2_000usize, 20_000] {
            let dir = tempfile::tempdir()?;
            fixture(dir.path(), n)?;
            let bytes = std::fs::metadata(log_path(dir.path()))?.len();

            // A pass reads the log about ten times.
            let started = Instant::now();
            let loads = 10u32;
            for _ in 0..loads {
                let (state, events) = load(dir.path())?;
                assert_eq!(events.len(), n);
                assert!(state.run.is_some());
            }
            let per_load = started.elapsed() / loads;

            // Then records a few events, each followed by a read, as a pass does.
            let appends = 20u32;
            let started = Instant::now();
            for k in 0..appends {
                commit(
                    dir.path(),
                    &Actor::Engine,
                    EventKind::TaskStatus {
                        task: "TST-0".to_string(),
                        message: format!("shprd test append {k}"),
                        progress: None,
                    },
                )?;
                let (_, events) = load(dir.path())?;
                assert_eq!(events.len(), n + k as usize + 1);
            }
            let per_append = started.elapsed() / appends;
            println!("PERF events={n} bytes={bytes} load={per_load:?} append+load={per_append:?}");
            // The parts: a warm load with nothing new, one synced append alone,
            // and handing out the folded state (shared, not copied).
            let started = Instant::now();
            for _ in 0..loads {
                load(dir.path())?;
            }
            let warm = started.elapsed() / loads;
            let started = Instant::now();
            for k in 0..appends {
                commit(
                    dir.path(),
                    &Actor::Engine,
                    EventKind::Escalated {
                        task: Some("TST-0".to_string()),
                        body: format!("shprd test card {k}"),
                        default_action: "wait".to_string(),
                    },
                )?;
            }
            let append_only = started.elapsed() / appends;
            let (state, _) = load(dir.path())?;
            let started = Instant::now();
            for _ in 0..loads {
                std::hint::black_box(std::sync::Arc::clone(&state));
            }
            let clone = started.elapsed() / loads;
            println!(
                "PERF-PARTS events={n} warm_load={warm:?} synced_append={append_only:?} state_handout={clone:?}"
            );

            // A pass holds what it read across its writes, so the next read
            // copies the shared state and events before it adds to them.
            let started = Instant::now();
            for k in 0..appends {
                let held = load(dir.path())?;
                commit(
                    dir.path(),
                    &Actor::Engine,
                    EventKind::TaskStatus {
                        task: "TST-1".to_string(),
                        message: format!("shprd test held {k}"),
                        progress: None,
                    },
                )?;
                let (_, events) = load(dir.path())?;
                assert_eq!(events.len(), held.1.len() + 1);
                drop(held);
            }
            let held = started.elapsed() / appends;

            // A verb in a new process starts with nothing read: its first write
            // parses and folds the whole log once.
            let fresh = tempfile::tempdir()?;
            fixture(fresh.path(), n)?;
            let started = Instant::now();
            commit(
                fresh.path(),
                &Actor::Engine,
                EventKind::TaskStatus {
                    task: "TST-0".to_string(),
                    message: "shprd test cold".to_string(),
                    progress: None,
                },
            )?;
            let cold = started.elapsed();
            println!(
                "PERF-HELD events={n} held_across_append+load={held:?} cold_first_commit={cold:?}"
            );
        }
        Ok(())
    }
}
