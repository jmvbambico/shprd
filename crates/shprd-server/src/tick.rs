//! The tick inside the service: plan one pass, run it, record what it did.
//!
//! `shprd_core::tick` decides *what* to do; this module is the part that has
//! effects. One pass:
//!
//! 1. reads the run log and the derived status of every task;
//! 2. asks a [`FactsSource`] for what the log cannot hold — the forge's word on
//!    each pull request, which tasks have an agent running now, and which
//!    reviewers have written their findings;
//! 3. plans ([`shprd_core::tick::plan`]);
//! 4. runs each [`Step`] through the verbs the CLI already has — a start goes
//!    through the binary's spawn path, a review through its `agent review`, a
//!    verdict through the same [`shprd_core::gate::decide`] the review verdict
//!    verb uses, a landing through `shprd_git::land`;
//! 5. appends one ledger event per step that changed something and publishes it
//!    on the service's [`Hub`], so the web app and a Herdr mod see it;
//! 6. when a [`FallbackSource`] is wired, plans and runs the provider ladder —
//!    a nudge, a handover to the next line, or a give-up — and records what it did.
//!
//! A step that fails is recorded and logged and the pass carries on: one broken
//! landing must not stop a task from starting, and one bad pass must not stop
//! the loop. Two passes never overlap — the interval loop holds a permit — and a
//! pass that loses the race to another process's write simply re-reads the log.
//!
//! Nothing here reaches a network, a terminal or a model: the forge is a
//! [`Forge`], which a test hands a scripted one, the host is whoever answers
//! [`FactsSource::live`], and the spawn is a closure the caller passes
//! ([`Worker::start`]). The binary wires the real three up; the tests wire a
//! fake of each.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use shprd_core::config::{Config, MergePolicy};
use shprd_core::event::{
    Actor, EventKind, FallbackAction, LandOutcome, ProviderClass, ResourceAction, ResourceKind,
};
use shprd_core::gate;
use shprd_core::log::{Clock, SystemClock};
use shprd_core::rules::RuleError;
use shprd_core::state::{ResourceStatus, RunState, Task, TaskStatus};
use shprd_core::tick::{self, Facts, Input, Phase, PrFacts, Step};
use shprd_git::forge::Forge;
use shprd_git::git::Git;
use shprd_git::integrate;
use shprd_git::land::{self, LandError, Landing, LocalLanding};
use shprd_git::worktree::Layout;
use shprd_views::derived::{
    self, Activity, Derived, DerivedStatus, LiveAgent, LiveAgents, TaskSignal,
};
use shprd_views::pr;
use shprd_watch::fallback::{
    self, Action as LadderAction, AgentFacts, BackupDone, Config as LadderConfig, Role,
    State as LadderState,
};
use shprd_watch::records::ErrorKind as CutKind;

mod integration_pr;

use crate::clean;
use crate::error::ServerError;
use crate::hub::Hub;
use crate::layout_update::{self, LayoutUpdate};
use crate::ledger;
use crate::news::{self, NewsDesk, NewsSent};
use crate::pass;
use crate::service::AfterWrite;
use crate::start_queue;

/// Where the facts a pass needs come from.
///
/// It is a trait rather than a struct so a test drives the planner with a fake
/// forge and a fake host, and never a network or a terminal. Implementations
/// block — they shell out to `gh` in production — so the tick runs them on a
/// blocking thread.
pub trait FactsSource: Send + Sync {
    /// What the forge says about `task`'s pull request, or `None` when it could
    /// not be asked.
    ///
    /// `None` is the important half: a forge that is down, a repository with no
    /// remote or a branch nobody proposed says nothing, and the planner then
    /// takes no action that depends on the answer.
    fn pr(&self, task: &Task, state: &RunState) -> Option<PrFacts>;

    /// [`FactsSource::pr`], told which commit a landing of `task` would push
    /// this pass (`tips`, from the pass's one branch-tip read), or `None` when
    /// it was not read.
    ///
    /// The commit is what the wait for a checks verdict is timed at: a pull
    /// request left at an older head is replaced by that push, so its clock
    /// says nothing about the work that would land. The default keeps the
    /// forge's own head, which is the only commit a source without a tip read
    /// has.
    fn pr_at(&self, task: &Task, state: &RunState, _tip: Option<&str>) -> Option<PrFacts> {
        self.pr(task, state)
    }

    /// The tasks that have an agent running right now.
    fn live(&self, state: &RunState) -> BTreeSet<String>;

    /// Tells the source the engine reran `task`'s cancelled checks at `head`,
    /// so later facts count the rerun against the bound and restart the wait
    /// for a verdict. The default keeps no count.
    fn note_checks_rerun(&self, _task: &str, _head: &str) {}

    /// [`FactsSource::live`], but `None` when the host could not be asked: an
    /// error is not "nothing is live". The news pass skips on `None`, so a
    /// transient host error cannot read as stopped or stalled workers.
    fn live_checked(&self, state: &RunState) -> Option<BTreeSet<String>> {
        Some(self.live(state))
    }

    /// The live tasks whose agent is idle, each with when it was first seen
    /// idle (ms since the epoch).
    ///
    /// An agent that ended its turn without handing in is alive but not at
    /// work; the pass reads it as quiet, so the task stops holding a slot and
    /// reads "Needs you" once the grace has passed. The default says no agent
    /// is idle, which is the old behaviour.
    fn idle_since(&self, _state: &RunState, _now_ms: u64) -> BTreeMap<String, u64> {
        BTreeMap::new()
    }

    /// The live tasks whose agent is blocked (`Some(Blocked)`) or reports
    /// nothing (`None`), which the status rules read as they are. The default
    /// says every live agent is plainly at work.
    fn odd_states(&self, _state: &RunState) -> BTreeMap<String, Option<Activity>> {
        BTreeMap::new()
    }

    /// One checked reading of the host for a pass: the live tasks, the idle ones
    /// with when each was first seen idle, and the blocked or unreported ones.
    ///
    /// `None` is a host that could not be asked, which is "unknown", never "no
    /// agent is live": the caller takes no action that depends on the answer.
    /// The default composes the separate readings; the production source takes
    /// one reading from the host and shares it, so a pass asks the host once.
    fn reading(&self, state: &RunState, now_ms: u64) -> Option<HostReading> {
        let live = self.live_checked(state)?;
        let idle = self.idle_since(state, now_ms);
        let odd = if live.is_empty() {
            BTreeMap::new()
        } else {
            self.odd_states(state)
        };
        Some(HostReading {
            live,
            idle,
            odd,
            written: BTreeMap::new(),
        })
    }
}

/// What one checked reading of the host says about the run's workers.
#[derive(Debug, Clone, Default)]
pub struct HostReading {
    /// The tasks with an agent at work or waiting in its tab.
    pub live: BTreeSet<String>,
    /// The live tasks whose agent is idle, with when each was first seen so
    /// (ms since the epoch).
    pub idle: BTreeMap<String, u64>,
    /// The live tasks whose host state is blocked (`Some`) or unreported
    /// (`None`).
    pub odd: BTreeMap<String, Option<Activity>>,
    /// For a live task the host cannot report, when its session record was last
    /// written (ms since the epoch). The record is the only sign of life such a
    /// worker gives, so it stands in for the host's word on whether it is at
    /// work.
    pub written: BTreeMap<String, u64>,
}

/// One checked reading of the host for the run: the live tasks, the idle ones
/// and the blocked or unreported ones, or `None` when the host could not be
/// asked.
pub type ReadingFn = Arc<
    dyn Fn(
            &RunState,
        ) -> Option<(
            BTreeSet<String>,
            BTreeSet<String>,
            BTreeMap<String, Option<Activity>>,
            BTreeMap<String, u64>,
        )> + Send
        + Sync,
>;

/// A forge a pass may read and write from its own thread.
///
/// `Send + Sync` because a pass runs on a worker thread: `gh` is neither a
/// problem nor a surprise there, and the scripted forge a test uses keeps its
/// state behind a lock.
pub type SharedForge = Arc<dyn Forge + Send + Sync>;

/// Which tasks have an agent running, as the host reports it.
pub type LiveFn = Arc<dyn Fn(&RunState) -> BTreeSet<String> + Send + Sync>;

/// Which tasks have an agent running, or `None` when the host could not be asked.
pub type CheckedLiveFn = Arc<dyn Fn(&RunState) -> Option<BTreeSet<String>> + Send + Sync>;

/// Which live tasks have an agent that is idle, as the host reports it.
pub type IdleFn = Arc<dyn Fn(&RunState) -> BTreeSet<String> + Send + Sync>;

/// Which live tasks have a blocked or unreporting agent, as the host says.
pub type StatesFn = Arc<dyn Fn(&RunState) -> BTreeMap<String, Option<Activity>> + Send + Sync>;

/// The production facts: the forge the binary drives, and the host's agents.
pub struct LiveFacts {
    /// The forge a landing would use, and the one its facts come from.
    pub forge: SharedForge,
    /// Whether a task has a live agent, as the host and the watchdog see it.
    pub live: LiveFn,
    /// Which live tasks have an idle agent; `None` reads every live agent as
    /// at work.
    pub idle: Option<IdleFn>,
    /// Which live tasks have a blocked agent; `None` reads none as blocked.
    pub blocked: Option<StatesFn>,
    /// The live reading that says when the host could not be asked; `None`
    /// trusts [`LiveFacts::live`] always.
    pub checked: Option<CheckedLiveFn>,
    /// One reading that gives the live, idle and blocked sets together; when
    /// set, a pass asks the host once through it and the separate readings above
    /// are not used.
    pub reading: Option<ReadingFn>,
    /// When each task's pull request was first seen without a checks verdict at
    /// its current head, kept across passes: the head, when, and how many
    /// `keep waiting` answers had been given then (a new one restarts the wait).
    /// A restart of the service starts the wait again, which only delays a card.
    seen_unsettled: std::sync::Mutex<BTreeMap<String, (String, u64, usize)>>,
    /// Where `seen_unsettled` is kept on disk, so a restart of the service does
    /// not start the wait again; `None` keeps it in memory only.
    clock_file: Option<std::path::PathBuf>,
    /// How many times cancelled checks were rerun, by task and the commit.
    /// A restart of the service forgets it, which only allows the bound again.
    reruns: std::sync::Mutex<BTreeMap<String, (String, u32)>>,
    /// When each task was first seen idle, kept across passes.
    seen_idle: std::sync::Mutex<BTreeMap<String, u64>>,
    /// When the host was last read for idleness, so a long gap between two
    /// readings restarts the idle clocks (see [`IDLE_GAP_MS`]).
    last_idle_reading: std::sync::Mutex<Option<u64>>,
}

/// The wait clock as a file: one `task<TAB>commit<TAB>since_ms<TAB>kept` line each.
fn render_clock(seen: &BTreeMap<String, (String, u64, usize)>) -> String {
    seen.iter()
        .map(|(task, (commit, at, kept))| format!("{task}\t{commit}\t{at}\t{kept}\n"))
        .collect()
}

/// Reads [`render_clock`]'s file; `None` when a line is not one.
fn parse_clock(text: &str) -> Option<BTreeMap<String, (String, u64, usize)>> {
    text.lines()
        .map(|line| {
            let mut parts = line.split('\t');
            let task = parts.next()?.to_string();
            let commit = parts.next()?.to_string();
            let at = parts.next()?.parse().ok()?;
            let kept = parts.next()?.parse().ok()?;
            Some((task, (commit, at, kept)))
        })
        .collect()
}

/// The longest gap between two host readings that still counts as watching an
/// agent be idle. Past it the passes stalled (a loaded machine, a host that did
/// not answer), and two sightings that far apart prove nothing about the time
/// between them: the agent may have worked through it. The idle clock restarts.
pub const IDLE_GAP_MS: u64 = 45_000;

impl LiveFacts {
    /// Facts from a forge and the host's live set, with no idle reading.
    pub fn new(forge: SharedForge, live: LiveFn) -> Self {
        Self {
            forge,
            live,
            idle: None,
            blocked: None,
            checked: None,
            reading: None,
            seen_unsettled: std::sync::Mutex::new(BTreeMap::new()),
            clock_file: None,
            reruns: std::sync::Mutex::new(BTreeMap::new()),
            seen_idle: std::sync::Mutex::new(BTreeMap::new()),
            last_idle_reading: std::sync::Mutex::new(None),
        }
    }

    /// The pull request facts for a status read from the forge: the verdict, and
    /// when the pull request was first seen without one at this head.
    fn pr_facts(
        &self,
        task: &Task,
        state: &RunState,
        status: shprd_git::forge::PrStatus,
        number: u64,
        tip: Option<&str>,
    ) -> PrFacts {
        let open = !status.merged;
        let unsettled = open && status.checks_passed.is_none();
        // The wait is timed at the commit a landing would push, not at the
        // forge's head: a pull request behind the tip is replaced by the push
        // and the planner lands it rather than waiting. With no tip read, the
        // forge's head is the only commit there is.
        let at_commit = tip.unwrap_or(&status.head_sha).to_string();
        let at_commit_for_reruns = at_commit.clone();
        let mut seen = self
            .seen_unsettled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let since = if unsettled {
            let kept = shprd_core::gate::checks_kept_waiting(state, &task.id, &at_commit);
            let now = SystemClock.now_ms();
            let entry = seen
                .entry(task.id.clone())
                .and_modify(|(seen_at, at, seen_kept)| {
                    if *seen_at != at_commit || *seen_kept != kept {
                        *seen_at = at_commit.clone();
                        *at = now;
                        *seen_kept = kept;
                    }
                })
                .or_insert((at_commit, now, kept));
            Some(entry.1)
        } else {
            seen.remove(&task.id);
            None
        };
        if let Some(path) = &self.clock_file {
            let text = render_clock(&seen);
            if std::fs::read_to_string(path).ok().as_deref() != Some(text.as_str()) {
                // A clock that cannot be written only delays a card after a restart.
                let _ = std::fs::write(path, text);
            }
        }
        let reruns = self
            .reruns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&task.id)
            .filter(|(commit, _)| *commit == at_commit_for_reruns)
            .map_or(0, |(_, count)| *count);
        PrFacts {
            checks_cancelled: if unsettled {
                status.checks_detail.cancelled.clone()
            } else {
                Vec::new()
            },
            checks_reruns: reruns,
            open,
            merged: status.merged,
            checks: status.checks_passed,
            head: Some(status.head_sha),
            number: Some(number),
            checks_since_ms: since,
            checks_none_reported: unsettled && status.checks_detail.none_reported,
            conflicting: open && status.checks_detail.conflicting,
            checks_unfinished: if unsettled {
                status.checks_detail.unfinished
            } else {
                Vec::new()
            },
        }
    }

    /// The same facts with a live reading that can say "could not ask".
    pub fn with_checked(mut self, checked: CheckedLiveFn) -> Self {
        self.checked = Some(checked);
        self
    }

    /// The same facts with the checks wait clock kept in `path`: it is read now
    /// and written whenever it changes, so a restart keeps the wait.
    pub fn with_clock_file(mut self, path: std::path::PathBuf) -> Self {
        let loaded = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| parse_clock(&text))
            .unwrap_or_default();
        self.seen_unsettled = std::sync::Mutex::new(loaded);
        self.clock_file = Some(path);
        self
    }

    /// The same facts with one shared reading of the host.
    pub fn with_reading(mut self, reading: ReadingFn) -> Self {
        self.reading = Some(reading);
        self
    }

    /// The same facts with the host's blocked reading.
    pub fn with_blocked(mut self, blocked: StatesFn) -> Self {
        self.blocked = Some(blocked);
        self
    }

    /// The same facts with the host's idle reading.
    pub fn with_idle(mut self, idle: IdleFn) -> Self {
        self.idle = Some(idle);
        self
    }
}

impl FactsSource for LiveFacts {
    fn note_checks_rerun(&self, task: &str, head: &str) {
        let mut reruns = self
            .reruns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = reruns
            .entry(task.to_string())
            .or_insert_with(|| (head.to_string(), 0));
        if entry.0 != head {
            *entry = (head.to_string(), 0);
        }
        entry.1 += 1;
        drop(reruns);
        // The rerun starts a new wait: a card follows only when the fresh run
        // does not settle either.
        let mut seen = self
            .seen_unsettled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = seen.get_mut(task) {
            entry.1 = SystemClock.now_ms();
        }
    }

    /// The forge's word on the task's pull request, timed at the commit a
    /// landing would push.
    ///
    /// The pull request is found by the task's branch, which is how
    /// `shprd_git::land` finds it too, so a pull request a human opened by hand
    /// for that branch counts as the task's.
    fn pr_at(&self, task: &Task, state: &RunState, tip: Option<&str>) -> Option<PrFacts> {
        let branch = task
            .latest_attempt()
            .map(|attempt| attempt.branch.as_str())?;
        let known = task.pr.as_ref();
        let forge = self.forge.as_ref();
        match forge.find_open(branch) {
            Ok(Some(found)) => {
                let status = forge.status(found.number).ok()?;
                Some(self.pr_facts(task, state, status, found.number, tip))
            }
            Ok(None) => {
                // Nothing is open. A pull request the log knows about may still
                // have merged, and that is the fact worth having.
                // No pull request at all is a fact too, and the planner needs
                // it to know a landing has one to open.
                let Some(number) = known.map(|known| known.number) else {
                    return Some(PrFacts::default());
                };
                let status = forge.status(number).ok()?;
                // Only a pull request the forge says is closed and unmerged is
                // no pull request for the task: the landing opens a fresh one
                // for the current head, and an approval is never tied to the
                // closed one. Anything else (open, or the forge cannot say)
                // keeps its number, head and checks as before.
                //
                // `find_open` said nothing is open for the branch. The pull
                // request is recorded as closed only on the forge's positive
                // word: the newest pull request for the branch is closed. When
                // the newest look errors or finds nothing, the forge has not
                // said it is closed, so the record is kept as it was.
                let closed =
                    !status.merged && matches!(forge.newest(branch), Ok(Some(look)) if !look.open);
                if closed {
                    return Some(PrFacts::default());
                }
                Some(self.pr_facts(task, state, status, number, tip))
            }
            // The forge could not be asked: the pass takes no action that
            // depends on its answer.
            Err(_) => None,
        }
    }

    /// [`FactsSource::pr`] with no tip read: the forge's own head times the
    /// wait.
    fn pr(&self, task: &Task, state: &RunState) -> Option<PrFacts> {
        self.pr_at(task, state, None)
    }

    fn live(&self, state: &RunState) -> BTreeSet<String> {
        (self.live)(state)
    }

    fn live_checked(&self, state: &RunState) -> Option<BTreeSet<String>> {
        match &self.checked {
            Some(checked) => checked(state),
            None => Some((self.live)(state)),
        }
    }

    fn odd_states(&self, state: &RunState) -> BTreeMap<String, Option<Activity>> {
        self.blocked
            .as_ref()
            .map_or_else(BTreeMap::new, |blocked| blocked(state))
    }

    fn idle_since(&self, state: &RunState, now_ms: u64) -> BTreeMap<String, u64> {
        let Some(idle) = &self.idle else {
            return BTreeMap::new();
        };
        self.track_idle(idle(state), now_ms)
    }

    fn reading(&self, state: &RunState, now_ms: u64) -> Option<HostReading> {
        let Some(reading) = &self.reading else {
            let live = self.live_checked(state)?;
            let idle = self.idle_since(state, now_ms);
            let odd = if live.is_empty() {
                BTreeMap::new()
            } else {
                self.odd_states(state)
            };
            return Some(HostReading {
                live,
                idle,
                odd,
                written: BTreeMap::new(),
            });
        };
        // A host that could not be asked leaves the idle clocks as they were: an
        // error is no sighting, so it neither starts nor restarts a grace.
        let (live, idle, odd, written) = reading(state)?;
        Some(HostReading {
            live,
            idle: self.track_idle(idle, now_ms),
            odd,
            written,
        })
    }
}

impl LiveFacts {
    /// Keeps when each task was first seen idle, across passes.
    fn track_idle(&self, now_idle: BTreeSet<String>, now_ms: u64) -> BTreeMap<String, u64> {
        let Ok(mut seen) = self.seen_idle.lock() else {
            return BTreeMap::new();
        };
        if let Ok(mut last) = self.last_idle_reading.lock() {
            if last.is_some_and(|at| now_ms.saturating_sub(at) > IDLE_GAP_MS) {
                seen.clear();
            }
            *last = Some(now_ms);
        }
        // A task that is no longer idle starts its grace over next time.
        seen.retain(|task, _| now_idle.contains(task));
        for task in now_idle {
            seen.entry(task).or_insert(now_ms);
        }
        seen.clone()
    }
}

/// The asks open at one look, as (task, ask) pairs.
type OpenAsks = BTreeSet<(String, String)>;

/// The asks each repository had open on the pass before, by repository.
fn open_ask_memory() -> &'static std::sync::Mutex<BTreeMap<PathBuf, OpenAsks>> {
    static OPEN: std::sync::OnceLock<std::sync::Mutex<BTreeMap<PathBuf, OpenAsks>>> =
        std::sync::OnceLock::new();
    OPEN.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()))
}

/// Whether an ask open in `before` is no longer open in `now`.
fn ask_set_shrank(before: &BTreeSet<(String, String)>, now: &BTreeSet<(String, String)>) -> bool {
    before.iter().any(|key| !now.contains(key))
}

/// The coordinator cuts a nudge was already sent for, by repository and cut.
fn coordinator_nudges() -> &'static std::sync::Mutex<BTreeSet<String>> {
    static NUDGED: std::sync::OnceLock<std::sync::Mutex<BTreeSet<String>>> =
        std::sync::OnceLock::new();
    NUDGED.get_or_init(|| std::sync::Mutex::new(BTreeSet::new()))
}

/// Whether the coordinator was already nudged for `cut` in `repo`.
fn coordinator_nudged(repo: &Path, cut: &str) -> bool {
    coordinator_nudges()
        .lock()
        .is_ok_and(|set| set.contains(&format!("{}|{cut}", repo.display())))
}

/// Remembers that the coordinator was nudged for `cut` in `repo`.
fn remember_coordinator_nudge(repo: &Path, cut: &str) {
    if let Ok(mut set) = coordinator_nudges().lock() {
        // A newer cut replaces the repository's older ones: the set holds one
        // entry per repository, so it never grows with the service's life.
        let prefix = format!("{}|", repo.display());
        set.retain(|entry| !entry.starts_with(&prefix));
        set.insert(format!("{prefix}{cut}"));
    }
}

/// The base commit each running task was last trial-merged against, by
/// repository and task, so a pass trial-merges a task once per landing.
fn clash_checked() -> &'static std::sync::Mutex<BTreeMap<String, String>> {
    static CHECKED: std::sync::OnceLock<std::sync::Mutex<BTreeMap<String, String>>> =
        std::sync::OnceLock::new();
    CHECKED.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()))
}

/// What a running worker is told when the base moved under it and now clashes.
fn clash_warning(base: &str, files: &[String], landed: &[String]) -> String {
    let mut text = format!(
        "Heads up: work landed on {base} and your branch would now conflict with it in: {}.",
        files.join(", ")
    );
    if !landed.is_empty() {
        text.push_str(" Landed since you branched: ");
        text.push_str(&landed.join("; "));
        text.push('.');
    }
    text.push_str(&format!(
        " Please merge {base} into your branch now, resolve the clash keeping both sides' work, \
         commit, and carry on."
    ));
    text
}

/// A fallback host, shared with the pass that runs it.
pub type FallbackSourceArc = Arc<dyn FallbackSource>;

/// Where the fallback ladder's facts and effects come from.
///
/// The ladder itself is pure ([`shprd_watch::fallback::plan`]); this is the
/// only part that reads a transcript, probes a CLI or writes to a terminal, so
/// a test drives the whole ladder with a scripted host and no agent process.
pub trait FallbackSource: Send + Sync {
    /// Every live agent and what its own record says about it.
    ///
    /// A reviewer is included with [`shprd_watch::fallback::Role::Reviewer`] so
    /// the planner can leave it alone; an agent whose record cannot be read is
    /// simply absent, because an unreadable transcript is not a cut.
    fn agents(&self, state: &RunState) -> Vec<AgentFacts>;

    /// The programs installed on this machine.
    fn installed(&self) -> BTreeSet<String>;

    /// The programs (or whole `program/model` lines) signed in on this
    /// machine, and those whose probe could not answer, for the ladder's
    /// `lines`: a program whose sign-in depends on its model (pi) is probed
    /// with each line's model.
    fn sign_ins(&self, lines: &[String]) -> fallback::SignIns;

    /// What a backup of `task` needs to know about the work so far.
    ///
    /// Built when a backup is planned, not on every pass a cut stands: it reads
    /// git and the whole record (NA18). The default is empty, for a source whose
    /// facts already carry a handover.
    fn handover(&self, _state: &RunState, _task: &str) -> fallback::Handover {
        fallback::Handover::default()
    }

    /// Send `text` to the agent working on `task`.
    fn nudge(&self, task: &str, agent: &str, text: &str) -> Result<String, String>;

    /// Start the line `to` (`program` or `program/model`) in `task`'s
    /// attempt's own worktree and branch, with `brief`.
    fn backup(
        &self,
        task: &str,
        attempt: u32,
        from: &str,
        to: &str,
        brief: &str,
    ) -> Result<String, String>;
}

/// What running one plan step did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepReport {
    /// The action's name: `start`, `review`, `verdict`, `land`, `mark_landed`,
    /// `needs_you`, `send_back`, `escalate`, `nudge`, `backup` or `give_up`.
    pub action: String,
    /// The task it was about.
    pub task: String,
    /// True when the step did what the plan wanted.
    pub ok: bool,
    /// One line saying what happened, for a human or a log.
    pub detail: String,
    /// The log sequence the step appended, when it appended one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
}

impl StepReport {
    /// A step that worked.
    fn done(step: &Step, detail: impl Into<String>, seq: Option<u64>) -> Self {
        Self::ok(step.action(), step.task(), detail, seq)
    }

    /// A step that failed; the pass goes on with the next one.
    fn failed(step: &Step, detail: impl Into<String>) -> Self {
        Self::err(step.action(), step.task(), detail)
    }

    /// A ladder action that worked.
    fn ok(action: &str, task: &str, detail: impl Into<String>, seq: Option<u64>) -> Self {
        Self {
            action: action.to_string(),
            task: task.to_string(),
            ok: true,
            detail: detail.into(),
            seq,
        }
    }

    /// A ladder action that failed.
    fn err(action: &str, task: &str, detail: impl Into<String>) -> Self {
        Self {
            action: action.to_string(),
            task: task.to_string(),
            ok: false,
            detail: detail.into(),
            seq: None,
        }
    }

    /// This report with the real cause of its failure on the lines after the
    /// plain one: the command, its exit code and the last lines of its stderr.
    /// The first line is what a person reads (`shprd status` shows only it); the
    /// rest is what the pass's record keeps for whoever has to find out why.
    fn with_cause(mut self, cause: Option<String>) -> Self {
        if let Some(cause) = cause {
            self.detail = format!("{}\n{cause}", self.detail);
        }
        self
    }
}

/// Marks an update that waits for free disk space.
#[derive(Debug)]
struct DiskHeld;

/// What the landing queue's row says while its head waits for free disk space.
pub(crate) const LAND_DISK_HOLD: &str = "Waiting for free disk space";

/// The error text an update returns when its checks ran out of disk.
const NO_SPACE: &str = "the checks ran out of disk space";

/// One task's update onto its base: what [`Worker::update_one`] reads.
struct Update<'a> {
    config: &'a Config,
    state: &'a RunState,
    task: &'a Task,
    worktree: &'a Path,
    branch: &'a str,
    base_name: &'a str,
    base_ref: &'a str,
    /// How long one landing check may run (`tasks.check_timeout_mins`); a limit of
    /// zero minutes is no limit.
    check_timeout: Duration,
    /// `tasks.generated_paths`: globs of files a clash in may be rebuilt.
    generated_paths: Vec<String>,
    /// `tasks.generated_command`: what rebuilds them; empty never rebuilds.
    generated_command: String,
}

/// How the checks that follow an update went.
enum UpdateChecks {
    /// Every check passed.
    Passed,
    /// A check failed; this is the last step that did.
    Failed(shprd_core::event::GateStep),
    /// A check ran out of disk space.
    NoSpace,
}

/// The time limit for one landing check: `minutes` of `tasks.check_timeout_mins`,
/// where zero means no limit (a century, so the deadline sum cannot overflow).
fn check_timeout_limit(minutes: u32) -> Duration {
    if minutes == 0 {
        Duration::from_secs(100 * 365 * 24 * 3600)
    } else {
        Duration::from_secs(u64::from(minutes) * 60)
    }
}

/// The finding's detail for a landing check that failed: the command, why the
/// run stopped (a time limit names the setting that sets it) and its digest.
fn check_failure_detail(failed: &shprd_core::event::GateStep, base_name: &str) -> String {
    let timed_out = failed.exit_code.is_none()
        && failed
            .output_tail
            .starts_with(shprd_git::gate::TIMED_OUT_PREFIX)
        && failed.output_tail.contains("time limit");
    let setting = if timed_out {
        "\nThe limit is the `tasks.check_timeout_mins` setting; raise it, or set it to 0 for no limit, if the checks just need longer.\n"
    } else {
        ""
    };
    format!(
        "`{}` failed on the task merged with the latest {base_name}:{setting}\n{}",
        failed.command, failed.output_tail
    )
}

/// A landing that failed: the line a person reads, and the real cause.
struct LandFail {
    /// The plain line, when the failure is one a person is already told in full
    /// (a clash, a refusal); `None` for a raw error, which gets the generic line.
    line: Option<String>,
    /// The command, its exit code and the last lines of its stderr.
    cause: String,
}

impl LandFail {
    /// A failure of `step` (a few plain words: "reading the branch tip") whose
    /// raw error is `err`.
    fn at(task: &str, step: &str, err: impl std::fmt::Display) -> Self {
        Self {
            line: Some(format!(
                "Couldn't merge {task}: it hit a problem on this machine while {step}, and the details are in the shprd log"
            )),
            cause: land::tail_lines(&format!("{step}: {err}")),
        }
    }
}

impl From<String> for LandFail {
    fn from(cause: String) -> Self {
        Self {
            line: None,
            cause: land::tail_lines(&cause),
        }
    }
}

/// What one pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TickReport {
    /// The run the pass advanced, when the repository has one.
    ///
    /// It is what lets a caller that started before `shprd run start` say the
    /// run exists now, without asking the log again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// Every step the pass ran, in plan order.
    pub steps: Vec<StepReport>,
    /// What the pass told each space's coordinator, when a news desk is wired.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub news: Vec<NewsSent>,
    /// How long the loop should wait before the next pass, in seconds.
    ///
    /// It is the interval this pass actually read from the settings, so
    /// `tasks.tick_secs` (and the old `[tick] interval_secs`) takes effect on a
    /// running service with no restart: the loop sleeps what the last pass
    /// answered rather than the interval the service started with (M10 gate bug
    /// 4). `None` on a pass that did not resolve one, which leaves the loop's
    /// own interval standing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
}

impl TickReport {
    /// The log sequence the pass last published, if it published anything.
    pub fn last_seq(&self) -> Option<u64> {
        self.steps.iter().filter_map(|step| step.seq).max()
    }

    /// True when every step that ran also worked.
    pub fn ok(&self) -> bool {
        self.steps.iter().all(|step| step.ok)
    }

    /// How long the loop should wait before the next pass.
    ///
    /// The interval from this pass's settings when it resolved one, else
    /// `fallback` (the interval the loop was started with).
    pub fn next_interval(&self, fallback: Duration) -> Duration {
        match self.interval_secs {
            Some(secs) if secs > 0 => Duration::from_secs(secs),
            _ => fallback,
        }
    }
}

/// What the tick needs to start an agent on a task.
///
/// The spawn path belongs to the binary — it writes a brief, creates a worktree
/// and opens a tab — so the service calls the same function the CLI's
/// `agent spawn` does, passed in as a closure. It returns one line about what it
/// did.
pub type Starter = Arc<dyn Fn(&Path, &str) -> Result<String, String> + Send + Sync>;

/// What the tick needs to start the reviewer on a task that handed in.
///
/// It is the binary's `agent review`, passed in the way [`Starter`] is, so the
/// engine and a person start a review through exactly one code path. The
/// closure returns one line about the reviewer it opened.
pub type Reviewer = Arc<dyn Fn(&Path, &str) -> Result<String, String> + Send + Sync>;

/// What the tick needs to hand a landing clash back to the attempt's own worker.
///
/// The binary passes a closure that reaches the worker through the host: typed
/// into its open session or, when the pane is gone, the program resumed on its
/// own session. It takes the repository, the task and the message to deliver,
/// and answers how the worker was reached (`Ok`, one plain phrase) or why no
/// session could be (`Err`), which sends the task back for a fresh attempt as
/// before.
pub type ClashFixer = Arc<dyn Fn(&Path, &str, &str) -> Result<String, String> + Send + Sync>;

/// What the tick needs to move a review off a reviewer that is out of quota.
///
/// The binary passes its own `review::switch_exhausted`, which looks at every
/// running reviewer's pane, remembers a spent program as dry and starts the
/// review again on the next reviewer in the settings list. The closure takes
/// the repository and reports what it did.
pub type ReviewSwitcher = Arc<dyn Fn(&Path) -> Vec<shprd_core::review::ReviewSwitch> + Send + Sync>;

/// What a look at a review that has been out past the stuck threshold found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StuckVerdict {
    /// The reviewer is still working, or its output is still changing: nothing
    /// is raised, however long the review has taken.
    Alive,
    /// The reviewer was gone, or idle with no verdict, and shprd started the
    /// review again itself: no card.
    Restarted,
    /// The reviewer is not working and could not be started again: only now a
    /// card is raised (and the coordinator is told it needs a decision).
    Dead,
}

/// What the tick asks before it raises a stuck-review card: the repository, the
/// task, the attempt and the reviewer the request named.
///
/// The binary passes `review::probe_stuck`, which reads the reviewer's pane and
/// restarts a reviewer that is gone or idle with no verdict.
pub type StuckProbe = Arc<dyn Fn(&Path, &str, u32, &str) -> StuckVerdict + Send + Sync>;

/// What the tick needs to close a reviewer's tab once its verdict is recorded.
///
/// The verdict itself is the service's to decide and record; the tab belongs to
/// the host, so the binary passes the same `review::close_reviewer` the verb
/// calls. A failure closes nothing and is logged: the verdict is already in the
/// log, and failing the step would tell the caller the review decided nothing.
pub type ReviewCloser = Arc<dyn Fn(&Path, &str, u32) -> Result<(), String> + Send + Sync>;

/// What the tick needs to stop a landed task's agents.
///
/// A landing is the engine's record and the agents are the host's, so the binary
/// passes the same `spawn::stop_task_agents` the CLI's `agent integrate` uses:
/// the worker's and the reviewer's handles are in the records shprd wrote for
/// the task, and only those are in reach. A host that refuses the close is
/// logged and never fails the step: the landing is already in the log.
pub type WorkerCloser = Arc<dyn Fn(&Path, &str) -> Result<(), String> + Send + Sync>;

/// What the tick needs to close the cards whose prompt is gone and to watch
/// the reviewers that ended without a verdict.
///
/// The binary passes the watchdog's own sweep (`Watcher::sweep`), which reads
/// the host's panes: the service has no `shprd watch` beside it, so this is the
/// only way those checks run in a service-driven run. The closure takes the
/// repository and returns one line per thing it did.
pub type AskSweeper = Arc<dyn Fn(&Path) -> Vec<String> + Send + Sync>;

/// Everything one pass runs against.
pub struct Worker {
    /// The repository whose run log is advanced.
    pub repo: PathBuf,
    /// The home directory shprd keeps state in.
    pub home: PathBuf,
    /// The state directory the last pass's outcome is written to
    /// ([`crate::pass::LastPass`]).
    ///
    /// The binary resolves it from the state home once (`$XDG_STATE_HOME`, else
    /// `<home>/.local/state`) and passes it in, so a pass never reads the
    /// environment to find it.
    pub state_dir: PathBuf,
    /// The resolved config: the merge policy and the tick's own settings.
    pub config: Config,
    /// The facts outside the log.
    pub facts: Arc<dyn FactsSource>,
    /// The fallback ladder's transcript facts and effects.
    ///
    /// `None` when the caller has no watchdog wired: a pass then advances tasks
    /// as before and never nudges or backs anything up.
    pub fallback: Option<Arc<dyn FallbackSource>>,
    /// The forge a landing drives. It is the same one the facts come from, so a
    /// pass reads and writes one forge's story rather than two.
    pub forge: SharedForge,
    /// True when the repository has no remote or no forge: a landing then goes
    /// to the run's integration branch in shprd's own worktree, with no push and
    /// no pull request.
    pub local: bool,
    /// Starts an agent on a task.
    pub start: Starter,
    /// Hands a landing clash back to the attempt's own worker, in the session it
    /// still has.
    ///
    /// `None` when the caller has no host to reach a worker through (a test, a
    /// record-only pass): a clash then goes back for a fresh attempt, as it
    /// always did.
    pub fix_clash: Option<ClashFixer>,
    /// Starts the engine's reviewer on a hand-in.
    ///
    /// `None` when the caller has no review path (a record-only pass): the
    /// planner then plans no `review` step. Whether a reviewer is configured is
    /// asked of the settings on every pass, not fixed here.
    pub review: Option<Reviewer>,
    /// Closes the reviewer's tab once its verdict is recorded.
    ///
    /// `None` when the caller has no host (a test, a record-only pass): a
    /// verdict is still recorded, and nothing is left open to close.
    pub close_reviewer: Option<ReviewCloser>,
    /// Moves a review off a reviewer that is out of quota.
    ///
    /// `None` when the caller has no host (a test, a record-only pass).
    pub switch_reviewers: Option<ReviewSwitcher>,
    /// Looks at a review that is past the stuck threshold before a card is
    /// raised: a working reviewer raises nothing, a gone or idle one is
    /// restarted once with no card.
    ///
    /// `None` when the caller has no host (a test, a record-only pass): the
    /// card is raised as the clock says.
    pub probe_stuck: Option<StuckProbe>,
    /// Closes a landed task's space once the landing is recorded.
    ///
    /// `None` when the caller has no host (a test, a record-only pass): a
    /// landing is still recorded, and nothing is left open to close. A landed
    /// task cannot come back to its space — only a failed review sends a task
    /// back, and only before it is integrated — so this is the last moment the
    /// worker's tab is still useful.
    pub close_worker: Option<WorkerCloser>,
    /// Closes the cards whose prompt is gone and watches the reviewers.
    ///
    /// `None` when the caller has no host (a test, a record-only pass).
    pub sweep_asks: Option<AskSweeper>,
    /// Who the pass's writes act as. The engine, always: the tick is shprd's
    /// own automation rather than a human's or an agent's action.
    pub actor: Actor,
    /// The step the binary runs after a write (its dagr projection).
    pub after_write: Option<AfterWrite>,
    /// The service's change counter, so a write wakes the UIs.
    pub hub: Hub,
    /// Where a pass's news goes.
    ///
    /// `None` when the caller wired nobody to tell: a pass then advances tasks
    /// as before and keeps no news. A wired desk still tells nobody when the run
    /// has no coordinator pane recorded, and keeps the lines for a later pass.
    pub news: Option<NewsDesk>,
    /// Reads the free space of the worktree root's volume for the disk floor
    /// (`tasks.min_free_gb`).
    ///
    /// `None` when the caller has no disk to guard (a test, a record-only
    /// pass): no start is then held.
    pub free_space: Option<crate::disk::FreeSpace>,
    /// Where the agent programs keep their session history, so a finished
    /// task's can be deleted with its folders (`tasks.clear_history`).
    ///
    /// `None` when the caller has no programs to ask (a test, a record-only
    /// pass): no history is then looked for.
    pub history: Option<crate::history::HarnessHistory>,
}

/// How long an idle repository waits between two network realigns.
///
/// Realigning runs a `git fetch`, so doing it on every 15 s pass is up to 240
/// network calls an hour per repository for a branch that only a landing or a
/// sync moves.
const REALIGN_EVERY: Duration = Duration::from_secs(300);

/// Whether `repo` is due a realign now; `reset` marks it due for the next call.
fn realign_due(repo: &Path, reset: bool) -> bool {
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::time::Instant;
    static LAST: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());
    let Ok(mut last) = LAST.lock() else {
        return true;
    };
    if reset {
        last.remove(repo);
        return false;
    }
    let now = Instant::now();
    match last.get(repo) {
        Some(at) if now.duration_since(*at) < REALIGN_EVERY => false,
        _ => {
            last.insert(repo.to_path_buf(), now);
            true
        }
    }
}

/// The activity the status rules read for a live task, from what the host said.
///
/// A blocked agent reads blocked, so it shows "Needs you · asks" even with no
/// hook ask. A program the host cannot report at all (`Some(None)`: its tab is
/// listed, its launch record says the host never hears it) is not silent
/// evidence of anything: it stays at work, as it did before the host's word was
/// read, rather than reading "Waits for your reply" once its start grace ends.
/// An agent seen idle reads idle, and every other live agent is at work.
///
/// A program the host cannot report is judged by its record instead:
/// `written` is when its session record was last written, and one that has not
/// moved for [`shprd_views::news::QUIET_MS`] is an agent that wedged or ended
/// its turn, so it reads idle (quiet since that write) rather than at work for
/// ever. A record that cannot be found leaves it at work.
fn overlay_activity(
    host: Option<&Option<Activity>>,
    quiet: Option<u64>,
    written: Option<u64>,
    now_ms: u64,
) -> Option<Activity> {
    match host {
        Some(Some(state)) => Some(*state),
        Some(None) if unreported_quiet(written, now_ms).is_some() => Some(Activity::Idle),
        Some(None) => Some(Activity::Working),
        None if quiet.is_some() => Some(Activity::Idle),
        None => Some(Activity::Working),
    }
}

/// Since when an unreported worker's record has been still, when for long
/// enough to be quiet.
fn unreported_quiet(written: Option<u64>, now_ms: u64) -> Option<u64> {
    written.filter(|at| now_ms.saturating_sub(*at) >= shprd_views::news::QUIET_MS)
}

impl Worker {
    /// Runs one pass and records what it did.
    ///
    /// A log that cannot be read is the one failure that ends the pass: there is
    /// nothing to plan from. Everything after that is per step.
    pub fn tick(&self) -> Result<TickReport, ServerError> {
        let (mut state, _) = match ledger::load(&self.repo) {
            Ok(loaded) => loaded,
            Err(err) => {
                // Nothing else can move until the log can be read, so this is
                // the failure a person must hear about — recorded the same way
                // a failed step is, then raised as before.
                self.record(&pass::LastPass::unreadable(
                    &self.repo,
                    SystemClock.now_ms(),
                    err.to_string(),
                ));
                return Err(ServerError::Tick(err.to_string()));
            }
        };
        // A passed task whose branch only merged the integration branch since its
        // review has the same change as the one reviewed: its reviewed commit is
        // moved to the head, on the log, so it is not held as moved.
        // A passed task whose base moved is first brought onto it, by the
        // engine, with no card: the merge may then be re-pinned just below.
        if self.update_ready_tasks(&state)
            && let Ok((fresh, _)) = ledger::load(&self.repo)
        {
            state = fresh;
        }
        self.warn_running_clashes(&state);
        if self.repin_unchanged(&state)
            && let Ok((fresh, _)) = ledger::load(&self.repo)
        {
            state = fresh;
        }
        // A worktree an older build made has no `info/exclude` entries, so its
        // worker would see shprd's own state as an untracked change. The repair
        // is one file read per live worktree and writes nothing when the entries
        // are already there, so every pass makes it.
        self.repair_worktree_excludes(&state);
        // The settings are read on every pass, never kept from startup: a person
        // who changes the merge policy or the concurrency cap while the service
        // runs gets it on the next pass, exactly as the roles and the fallbacks
        // already do.
        let (config, interval) = self.pass_config();
        // An ask that timed out leaves the open set with no event: say so now,
        // so a page that refetches only on a notice drops the dead card.
        self.publish_ask_shrink(&state);
        // One reading of the host serves the whole pass. A host that could not be
        // asked is unknown, not empty: the steps that read which workers are
        // alive (a start, a send-back, a clean, the stall news) are held, and
        // everything else (forge reads, verdicts, landings that need no
        // liveness, the ask sweep, the release pass) goes on. The pass says so
        // in its last-pass record, and three in a row are one card.
        let reading = self.facts.reading(&state, SystemClock.now_ms());
        let host_known = reading.is_some();
        if !host_known {
            tracing::warn!("the host could not be asked: steps that need it are skipped");
        }
        let reading = reading.unwrap_or_default();
        let live = reading.live.clone();
        let (tips, moved) = self.tips_and_moved(&state);
        let mut facts = Facts {
            prs: self.state_prs(&state, &tips),
            live: live.clone(),
            live_unknown: !host_known,
            local: self.local,
            settled_findings: self.settled_findings(&state),
            rewritten_findings: self.rewritten_findings(&state),
            protected: self.protected_tasks(&state),
            moved,
            tips,
            overlaps: BTreeMap::new(),
            now_ms: SystemClock.now_ms(),
        };
        // The ladder's facts are read before the phases because a provider cut
        // is what makes a task read "Needs you" rather than "Working".
        let ladder = self.ladder_plan(&state);
        let phases = self.phases(&state, &facts, &reading, &ladder.retries);
        // A queued task that shares files with a running one waits for it; this
        // needs the phases, because a stalled or stopped task is not waited on.
        facts.overlaps = self.file_overlaps(&state, &phases, &reading, facts.now_ms);
        crate::snapshot::remember_facts(&state, &facts);
        let steps = tick::plan(&Input {
            state: &state,
            phases: &phases,
            facts: &facts,
            config: &config,
            // `tasks.review_rounds = 0` is Off: no review is asked for at all.
            review: self.review.is_some() && self.reviews_hand_ins() && config.review.rounds > 0,
        });
        let mut report = TickReport {
            run: state.run.as_ref().map(|run| run.run_id.clone()),
            interval_secs: interval,
            ..TickReport::default()
        };
        // A task whose step has failed the same way often enough has been put in
        // front of a person on an earlier pass. Repeating the identical warning
        // every fifteen seconds tells nobody anything new, so a step in that set
        // says it on the debug channel instead. The step still runs and its
        // failure is still recorded: what goes quiet is the terminal.
        let quiet = self.quiet_failures(&state);
        let landing = steps.iter().any(|step| matches!(step, Step::Land { .. }));
        self.clear_scope_waits(&state);
        if host_known {
            self.clear_host_cards(&state);
        }
        self.clear_disk_cards(&state);
        self.layout_cards(&state);
        let planned: BTreeSet<String> = steps.iter().map(|step| step.task().to_string()).collect();
        // A step that keeps failing the same way waits out a growing back-off
        // rather than run, and touch the forge, every pass. It is reported
        // with its last error, so the record of repeats carries on unchanged.
        let previous_failures = pass::Failures::read(&self.state_dir, &self.repo);
        let now_ms = SystemClock.now_ms();
        let mut held: BTreeSet<(String, String)> = BTreeSet::new();
        for step in steps {
            let hold = previous_failures
                .as_ref()
                .and_then(|failures| failures.held(step.task(), step.action(), now_ms));
            if let Some(run) = hold {
                held.insert((run.task.clone(), run.step.clone()));
                report.steps.push(StepReport::err(
                    step.action(),
                    step.task(),
                    run.error.clone(),
                ));
                continue;
            }
            let result = self.run_step(&config, &state, &step, &quiet);
            report.steps.push(result);
        }
        // Starts the cap held back (a retry, a start action, an agent spawn)
        // go next, once a slot is free, so a wait is never a refusal.
        self.start_queued(&config, &planned, host_known, &mut report);
        // With no land pending, the `_int` worktree must not hold the integration
        // branch: a base sync takes it back and nothing else lets it go.
        if !landing && let Some(run) = state.run.as_ref() {
            crate::snapshot::forget_land_hold(run);
        }
        if landing {
            // A landing may move the branch: the next idle pass realigns at
            // once rather than waiting out the interval.
            realign_due(&self.repo, true);
        } else {
            self.release_idle_integration(&state);
            if realign_due(&self.repo, false) {
                self.realign_integration(&state);
            }
        }
        // Finished tasks give their worktrees back after the steps, so a task
        // this pass just landed has its windows closed now and is cleaned on the
        // next pass, once those windows are gone.
        // Both read or change which workers are alive, so neither runs on a
        // pass that could not ask the host.
        if host_known {
            self.auto_clean(&facts.live, &mut report);
            // The ladder runs after the advance steps so a task this pass just
            // started is looked at on the next one, with its record already open.
            for action in &ladder.actions {
                report.steps.push(self.run_ladder(&state, action));
            }
        }
        // A review that has been out too long is a card, whatever its reviewer
        // is doing: the pass cannot see into the reviewer, only how long ago it
        // was asked.
        self.watch_reviews(SystemClock.now_ms());
        // A card whose prompt is gone, and a reviewer that ended without a
        // verdict, are the watchdog's to find; the service has none beside it.
        self.sweep_asks();
        // And the news last, from the log as the steps left it, so a task this
        // pass started is news on this pass rather than the next one.
        report.news = self.news_pass(&ladder.retries, host_known.then_some(&reading));
        // The release pull request reaches the board only clean and green: a
        // conflict is synced or told, a red check is told, both once.
        self.release_pass(&state);
        // With every task landed, the full checks and the one pull request.
        self.integration_pass(&state, &config);
        // A spent rate limit is told once, with the reset time, whichever of the
        // pass or the board's snapshot first ran into it.
        if let Some(line) = self.forge().take_notice() {
            tracing::warn!(%line, "the forge is rate limited");
            self.tell_coordinator(&state, &line);
        }
        if !host_known {
            report
                .steps
                .push(StepReport::err("host", "", HOST_UNKNOWN.to_string()));
        }
        self.record_failures(&report, &held);
        self.record(&pass::LastPass::of(
            &report,
            &self.repo,
            SystemClock.now_ms(),
        ));
        Ok(report)
    }

    /// Runs the watchdog's sweep and publishes what it changed.
    fn sweep_asks(&self) {
        if let Some(sweep) = &self.sweep_asks {
            for line in sweep(&self.repo) {
                tracing::info!(%line, "the sweep");
            }
        }
        if let Ok((state, _)) = ledger::load(&self.repo) {
            self.publish_ask_shrink(&state);
        }
    }

    /// Publishes a change when an ask that was open on the last look is not now.
    ///
    /// An ask leaves the open set by being answered, by a task that ended, or by
    /// its clock running out; the last has no event, so a client that refetches
    /// only on a notice would keep the card until something unrelated happened.
    fn publish_ask_shrink(&self, state: &RunState) {
        let now_ms = SystemClock.now_ms();
        let open: BTreeSet<(String, String)> = state
            .asks
            .iter()
            .filter(|(_, ask)| ask.is_open_at(now_ms))
            .map(|(key, _)| key.clone())
            .collect();
        let shrank = match open_ask_memory().lock() {
            Ok(mut memory) => {
                let before = memory.insert(self.repo.clone(), open.clone());
                before.is_some_and(|before| ask_set_shrank(&before, &open))
            }
            Err(_) => false,
        };
        if shrank {
            self.hub.poke();
        }
    }

    /// Starts the tasks whose start waited for a slot, while slots are free.
    ///
    /// A queued task leaves the queue when it started, or can no longer start
    /// (it is working, handed in, landed or gone); one the cap still holds
    /// back stays for the next pass. A task the pass planned a step for is left
    /// to that step.
    ///
    /// With the host unknown every queued start is held, not tried: a start
    /// spawns a worker and counts the live ones, and a failed try would drop
    /// the queued start. Each is recorded as skipped and kept in the queue for
    /// the first pass the host answers.
    fn start_queued(
        &self,
        config: &Config,
        planned: &BTreeSet<String>,
        host_known: bool,
        report: &mut TickReport,
    ) {
        if !host_known {
            for task in start_queue::waiting(&self.state_dir) {
                report.steps.push(StepReport::ok(
                    "start",
                    &task,
                    "skipped: the host could not be asked; the start stays queued",
                    None,
                ));
            }
            return;
        }
        for task in start_queue::waiting(&self.state_dir) {
            let Ok((state, _)) = ledger::load(&self.repo) else {
                return;
            };
            // A paused run starts nothing, queued starts included: they stay
            // queued and go out on the first pass after the resume.
            if state.paused {
                return;
            }
            let startable = state.tasks.get(&task).is_some_and(|found| {
                matches!(found.status, TaskStatus::Queued | TaskStatus::Failed)
            });
            if !startable {
                let _ = start_queue::dequeue(&self.state_dir, &task);
                continue;
            }
            if planned.contains(&task) {
                continue;
            }
            let working = state
                .tasks
                .values()
                .filter(|other| other.status == TaskStatus::Working)
                .count();
            if working >= usize::try_from(config.tick.max_running.max(1)).unwrap_or(usize::MAX) {
                return;
            }
            if self.disk_held().is_some() {
                return;
            }
            let step = Step::Start { task: task.clone() };
            match (self.start)(&self.repo, &task) {
                Ok(detail) if detail.starts_with(start_queue::QUEUED_PREFIX) => return,
                Ok(detail) => {
                    let _ = start_queue::dequeue(&self.state_dir, &task);
                    match self.report_spawn(&step, detail) {
                        Ok(done) => report.steps.push(done),
                        Err(reason) => report.steps.push(StepReport::failed(&step, reason)),
                    }
                }
                Err(reason) => {
                    // A start the rules refuse is not waiting for a slot.
                    let _ = start_queue::dequeue(&self.state_dir, &task);
                    report.steps.push(StepReport::failed(&step, reason));
                }
            }
        }
    }

    /// Closes a disk-floor card whose condition has cleared: free space is back
    /// above the floor (or the floor is off), so the card is no longer a need.
    ///
    /// Run on every pass, not only when a start is attempted, so a card does not
    /// outlive the shortage when nothing is waiting to start. A disk that cannot
    /// be read leaves the card as it is.
    fn clear_disk_cards(&self, state: &RunState) {
        use shprd_core::settings::Loaded;

        let open: Vec<u64> = state
            .escalations
            .iter()
            .filter(|escalation| {
                escalation.task.is_none()
                    && !escalation.by_agent
                    && crate::disk::is_card(&escalation.body)
                    && !state.dismissed_needs.contains(&escalation.seq)
            })
            .map(|escalation| escalation.seq)
            .collect();
        if open.is_empty() {
            return;
        }
        let Some(read) = self.free_space.as_ref() else {
            return;
        };
        let Ok(loaded) = Loaded::read(&self.home, Some(&self.repo)) else {
            return;
        };
        let floor_gb = loaded.resolve(None).tasks().min_free_gb;
        let layout = Layout::from_settings(&self.home, &self.repo);
        let cleared = floor_gb == 0
            || read(&layout.root)
                .is_some_and(|free| free >= u64::from(floor_gb) * crate::disk::GIB);
        if !cleared {
            return;
        }
        for need in open {
            if let Err(err) = self.commit(EventKind::NeedDismissed { need }) {
                tracing::warn!(%err, "could not close a cleared disk card");
            }
        }
    }

    /// Whether the run is paused now, reading the log again; `planned` is what
    /// the pass planned from, kept when the log cannot be read.
    fn paused_now(&self, planned: &RunState) -> bool {
        ledger::load(&self.repo).map_or(planned.paused, |(fresh, _)| fresh.paused)
    }

    /// Whether a new worker must wait for disk space; the reason when it must.
    ///
    /// Below `tasks.min_free_gb` the janitor's cleanup of past runs and handed-in
    /// build output runs first. If the disk is still below the floor, one
    /// run-wide card says how much is free and what the root holds, and nothing
    /// starts. The first check above the floor clears the hold, so starts resume
    /// by themselves. A running worker is never touched.
    fn disk_held(&self) -> Option<String> {
        use shprd_core::settings::Loaded;

        let read = self.free_space.as_ref()?;
        let loaded = Loaded::read(&self.home, Some(&self.repo)).ok()?;
        let floor_gb = loaded.resolve(None).tasks().min_free_gb;
        let marker = crate::disk::marker(&self.state_dir);
        if floor_gb == 0 {
            let _ = std::fs::remove_file(&marker);
            return None;
        }
        let floor = u64::from(floor_gb) * crate::disk::GIB;
        let layout = Layout::from_settings(&self.home, &self.repo);
        let mut free = read(&layout.root)?;
        if free >= floor {
            let _ = std::fs::remove_file(&marker);
            return None;
        }
        self.clean_for_space(&layout);
        free = read(&layout.root).unwrap_or(free);
        if free < floor {
            self.free_own_build_cache(read, &layout, floor_gb);
            free = read(&layout.root).unwrap_or(free);
        }
        if free >= floor {
            let _ = std::fs::remove_file(&marker);
            return None;
        }
        if !marker.exists() {
            let body = crate::disk::card_body(
                free,
                floor_gb,
                &layout.root,
                &crate::disk::holdings(&layout.root),
            );
            let raised = self.commit(EventKind::Escalated {
                task: None,
                body,
                default_action: String::from(
                    "shprd starts workers again by itself once free space is back above the floor; free some space, or lower Keep free on disk in Settings › Tasks",
                ),
            });
            match raised {
                Ok(_) => {
                    let written = std::fs::create_dir_all(&self.state_dir)
                        .and_then(|()| std::fs::write(&marker, b"held"));
                    if let Err(err) = written {
                        tracing::warn!(%err, "could not write the disk hold marker");
                    }
                }
                Err(err) => tracing::warn!(%err, "the disk floor card could not be recorded"),
            }
        }
        Some(format!(
            "{} free, below the {floor_gb} GB floor",
            shprd_git::janitor::human_size(free)
        ))
    }

    /// The environment that points a build of `task` in `worktree` at that
    /// task's own build folder (`tasks.build_cache`); empty when nothing is
    /// shared. No two worktrees build into one folder.
    pub fn build_cache_env(
        &self,
        run: &str,
        worktree: &std::path::Path,
        task: &str,
    ) -> Vec<(String, Option<String>)> {
        use shprd_core::settings::Loaded;

        let Ok(loaded) = Loaded::read(&self.home, Some(&self.repo)) else {
            return Vec::new();
        };
        let Some(repo_name) = self.repo.file_name().map(|n| n.to_string_lossy()) else {
            return Vec::new();
        };
        let layout = Layout::from_settings(&self.home, &self.repo);
        let setting = loaded.resolve(None).tasks().build_cache;
        shprd_git::build_cache::env(&setting, worktree, &layout, &repo_name, run, task)
    }

    /// Frees shprd's own build cache (idle tasks' folders, then the seed's
    /// incremental output and stale artifacts) for a start held by the disk
    /// floor, and logs what it freed.
    fn free_own_build_cache(&self, read: &crate::disk::FreeSpace, layout: &Layout, floor_gb: u32) {
        let Ok((state, _)) = ledger::load(&self.repo) else {
            return;
        };
        let Some(name) = self
            .repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            return;
        };
        let busy: Vec<String> = state
            .tasks
            .values()
            .filter(|task| task.status == shprd_core::state::TaskStatus::Working)
            .map(|task| task.id.to_string())
            .collect();
        let run = state.run.as_ref().map(|run| run.run_id.as_str());
        match crate::disk::guard(read, layout, &name, run, &busy, floor_gb) {
            Ok(Some(line)) | Err(line) => tracing::info!("{line}"),
            Ok(None) => {}
        }
    }

    /// With no open run, sweeps the stale run folders of closed or unknown runs:
    /// they are not the ledger's, so the open-run passes never reach them.
    fn sweep_stale_without_run(&self, layout: &Layout, state: &RunState) {
        let Some(name) = self
            .repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            return;
        };
        let Ok(Some(lock)) = integrate::try_lock_run_in(layout, &name, "stale-sweep") else {
            return;
        };
        let actions = shprd_git::janitor::scan(&self.repo, layout, &name, state, true);
        for outcome in shprd_git::janitor::execute(&self.repo, layout, &actions) {
            match outcome.result {
                Ok(kinds) => self.record_cleanup(kinds, ""),
                Err(error) if outcome.kept => {
                    tracing::info!(step = %outcome.action.describe(), %error, "a cleanup kept work in place");
                }
                Err(error) => {
                    tracing::warn!(step = %outcome.action.describe(), %error, "a stale folder cleanup failed")
                }
            }
        }
        drop(lock);
    }

    /// The janitor's disk cleanup, for a start that found the disk below its
    /// floor: past runs' worktrees and handed-in tasks' build output.
    fn clean_for_space(&self, layout: &Layout) {
        let Ok((state, _)) = ledger::load(&self.repo) else {
            return;
        };
        let free_build = shprd_core::settings::Loaded::read(&self.home, Some(&self.repo))
            .map(|loaded| loaded.resolve(None).tasks().free_build)
            .unwrap_or(true);
        let Some(run) = state.run.clone() else {
            self.sweep_stale_without_run(layout, &state);
            return;
        };
        let Some(name) = self
            .repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            return;
        };
        let Ok(Some(lock)) = integrate::try_lock_run_in(layout, &name, &run.run_id) else {
            return;
        };
        let mut actions = shprd_git::janitor::scan(&self.repo, layout, &name, &state, free_build);
        // Below the floor the open run's shared build cache goes too, unless a
        // task is building in it; the next build fills it again.
        let wanted: Vec<_> = shprd_git::janitor::plan_build_cache(layout, &name, &state, true)
            .into_iter()
            .filter(|action| !actions.contains(action))
            .collect();
        actions.extend(wanted);
        for outcome in shprd_git::janitor::execute(&self.repo, layout, &actions) {
            match outcome.result {
                // One action's events (an archive ref and the branch it
                // archived) are written together.
                Ok(kinds) => self.record_cleanup(kinds, ""),
                Err(error) => {
                    tracing::warn!(step = %outcome.action.describe(), %error, "a cleanup for space failed")
                }
            }
        }
        drop(lock);
    }

    /// Cleans up the worktrees, branches and windows of tasks that landed or were
    /// dropped, and the review packets nobody needs any more.
    ///
    /// `tasks.auto_clean` (on unless the person turned it off) gates the whole
    /// sweep. A task is cleaned only when [`clean::eligible`] says so: finished,
    /// nothing of it running, no open card. A finished task that still has a
    /// worker or reviewer window gets that window closed and waits for the next
    /// pass. The removals are the janitor's own plan, taken under the run's
    /// integration lock without waiting; one that fails is tried again on every
    /// later pass and, after [`clean::FAILURES_BEFORE_A_CARD`] passes in a row, is
    /// one run-wide card for the coordinator naming the path and git's error.
    fn auto_clean(&self, live: &BTreeSet<String>, report: &mut TickReport) {
        use shprd_core::settings::Loaded;

        let Ok(loaded) = Loaded::read(&self.home, Some(&self.repo)) else {
            return;
        };
        let tasks = loaded.resolve(None).tasks();
        if !tasks.auto_clean {
            // Deleting agent history is its own setting: it does not wait for
            // the cleanup of worktrees to be on.
            if tasks.clear_history {
                self.clear_history_alone(live, report);
            }
            return;
        }
        let Ok((state, events)) = ledger::load(&self.repo) else {
            return;
        };
        let Some(run) = state.run.clone() else {
            let layout = Layout::from_settings(&self.home, &self.repo);
            self.sweep_stale_without_run(&layout, &state);
            return;
        };
        let now_ms = SystemClock.now_ms();
        // A tab that is still open does not keep a finished task's worktree: the
        // pass closes it and cleans the task in the same pass. A tab that would
        // not close keeps the task live until a later pass.
        let mut live = live.clone();
        for task in clean::lingering(&state, &live) {
            let mut closed = self.close_worker_task(&task);
            // A reviewer tab keeps the task live as much as its worker's does,
            // so every attempt's reviewer is closed too.
            if let Some(entry) = state.tasks.get(&task) {
                for attempt in &entry.attempts {
                    closed &= self.close_reviewer_task(&task, attempt.n);
                }
            }
            if closed {
                live.remove(&task);
            }
        }
        let live = &live;
        let layout = Layout::from_settings(&self.home, &self.repo);
        let ready = clean::eligible(&state, live, now_ms);
        let mut failed: Vec<(String, String, String)> = Vec::new();
        let previous = clean::CleanFailures::read(&self.state_dir, &self.repo);
        let repo_name = self
            .repo
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let planned = clean::only_for(
            shprd_git::janitor::plan(&state, &events, &layout, now_ms, u32::MAX),
            &ready,
        );
        // A branch with a commit that is in neither the integration nor the
        // base branch is kept, whatever the ledger says about its task.
        let (mut actions, kept) = shprd_git::sweep::keep_unlanded(
            &self.repo,
            &layout,
            &state,
            planned,
            (!self.local).then(|| self.forge()),
        );
        for note in kept {
            tracing::info!(%note, "a cleanup kept unlanded work in place");
        }
        // The `origin` branch of a task that landed or was dropped goes with
        // it, whether or not the ledger ever recorded the push.
        actions.extend(shprd_git::sweep::landed_remote_branches(
            &self.repo,
            &layout,
            &state,
            &ready,
            (!self.local).then(|| self.forge()),
        ));
        // Past runs' worktrees and handed-in tasks' build output are found on
        // disk, not in the plan; a dirty past worktree is kept and reported as a step, never removed.
        if let Some(name) = repo_name.as_deref() {
            actions.extend(shprd_git::janitor::scan(
                &self.repo,
                &layout,
                name,
                &state,
                tasks.free_build,
            ));
        }
        // Another verb holds the lock: leave everything, and the failure record,
        // exactly as they were, and look again next pass.
        let lock = match repo_name
            .as_deref()
            .map(|name| integrate::try_lock_run_in(&layout, name, &run.run_id))
        {
            Some(Ok(Some(lock))) => Some(lock),
            Some(Ok(None)) | None => return,
            Some(Err(err)) => {
                tracing::warn!(%err, "could not take the integration lock for the cleanup");
                return;
            }
        };
        if !actions.is_empty() {
            for outcome in shprd_git::janitor::execute(&self.repo, &layout, &actions) {
                let task = outcome.action.task().cloned().unwrap_or_default();
                match outcome.result {
                    Ok(kinds) => {
                        // A remote branch the ledger never recorded has no
                        // record to close: the push is gone, nothing to write.
                        let recorded = match &outcome.action {
                            shprd_git::janitor::Action::DeleteRemoteBranch { branch } => state
                                .resources
                                .get(&(
                                    shprd_core::event::ResourceKind::RemoteBranch,
                                    branch.clone(),
                                ))
                                .is_some_and(|record| {
                                    record.status == shprd_core::state::ResourceStatus::Live
                                }),
                            _ => true,
                        };
                        if recorded {
                            self.record_cleanup(kinds, &task);
                        }
                        report.steps.push(StepReport::ok(
                            "clean",
                            &task,
                            outcome.action.describe(),
                            self.last_seq(),
                        ));
                    }
                    // A worktree kept on purpose (uncommitted work) is not a
                    // failure: no card, no retry count.
                    Err(error) if outcome.kept => {
                        tracing::info!(%task, step = %outcome.action.describe(), %error, "a cleanup kept work in place");
                    }
                    Err(error) => {
                        tracing::warn!(%task, step = %outcome.action.describe(), %error, "a cleanup failed; it is tried again");
                        failed.push((task, outcome.action.describe(), error));
                    }
                }
            }
        }
        drop(lock);
        let record = previous.next(&self.repo, &failed);
        for failure in record.reached_the_count() {
            self.raise_clean_card(failure);
        }
        if record != previous
            && let Err(err) = record.write(&self.state_dir)
        {
            tracing::warn!(%err, "could not write the cleanup failure record");
        }
        if tasks.clear_history
            && let Some(name) = repo_name.as_deref()
        {
            self.clear_finished_history(&state, &ready, &layout, name, report);
            self.clear_decided_reviews(&state, &layout, name);
        }
        let keep: BTreeSet<String> = if state.finished {
            BTreeSet::new()
        } else {
            BTreeSet::from([run.run_id])
        };
        let layout = Layout::from_settings(&self.home, &self.repo);
        let reviews = layout.reviews_root();
        for dir in clean::expire_review_packets(
            &reviews,
            std::time::SystemTime::now(),
            tasks.archive_after,
            &keep,
        ) {
            tracing::info!(dir = %dir.display(), "removed old review packets");
        }
        // A chat message's attachments are copies in the agent's folder, and
        // nothing removed them: a message may carry 250 MB and the live
        // repository held fifteen such folders (S23). They are the agent's to
        // read for as long as it works on the message, so the sweep is a day.
        for dir in crate::attachments::sweep(&self.repo, std::time::SystemTime::now()) {
            tracing::info!(dir = %dir.display(), "removed an old chat attachment folder");
        }
    }

    /// The history deletions alone, for a repository whose `tasks.auto_clean` is
    /// off but whose `tasks.clear_history` is on.
    fn clear_history_alone(&self, live: &BTreeSet<String>, report: &mut TickReport) {
        let Ok((state, _)) = ledger::load(&self.repo) else {
            return;
        };
        let Some(name) = self
            .repo
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            return;
        };
        let layout = Layout::from_settings(&self.home, &self.repo);
        let ready = clean::eligible(&state, live, SystemClock.now_ms());
        self.clear_finished_history(&state, &ready, &layout, &name, report);
        self.clear_decided_reviews(&state, &layout, &name);
    }

    /// Deletes the session history the agent programs kept for the folders of the
    /// tasks in `ready` (landed or dropped, nothing running), and, once, for every
    /// earlier task that landed or was dropped.
    ///
    /// Each deletion is one resource event, like a worktree removal. A folder is
    /// remembered once none of its history is left, so a later pass does not look
    /// again; a record written a moment ago, or one that would not delete, is looked
    /// at again on the next pass.
    fn clear_finished_history(
        &self,
        state: &RunState,
        ready: &BTreeSet<String>,
        layout: &Layout,
        repo_name: &str,
        report: &mut TickReport,
    ) {
        let Some(history) = &self.history else {
            return;
        };
        let mut done = crate::history::Done::read(&self.state_dir, &self.repo);
        let before = done.clone();
        let mut folders: Vec<(Option<String>, PathBuf)> = Vec::new();
        let mut ledgers: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        let mut taken: BTreeSet<PathBuf> = BTreeSet::new();
        // Every pass looks at the open run's finished tasks and at every closed
        // run's ledger not yet swept clean: a run archived after an earlier pass
        // is found, and a folder that was waiting or failed is tried again.
        for swept in
            crate::history::sweep_folders(layout, &self.repo, repo_name, state, ready, &done.runs)
        {
            if let Some(ledger) = &swept.ledger {
                ledgers
                    .entry(ledger.clone())
                    .or_default()
                    .push(swept.folder.clone());
            }
            if !done.folders.contains(&swept.folder.display().to_string())
                && taken.insert(swept.folder.clone())
            {
                folders.push((swept.task, swept.folder));
            }
        }
        if folders.is_empty() && ledgers.is_empty() {
            return;
        }
        let pass = history.clear(layout, repo_name, &folders);
        for cleared in &pass.cleared {
            let task = cleared.task.clone().unwrap_or_default();
            match &cleared.result {
                Ok(()) => {
                    if let Some(event) = cleared.event() {
                        self.record_cleanup(vec![event], &task);
                    }
                    report.steps.push(StepReport::ok(
                        "clean",
                        &task,
                        format!("deleted {}", cleared.found.describe()),
                        self.last_seq(),
                    ));
                }
                Err(error) => {
                    tracing::warn!(%task, history = %cleared.found.describe(), %error, "agent history could not be deleted; it is tried again");
                }
            }
        }
        for (_, folder) in &folders {
            if !pass.waiting.contains(folder) {
                done.folders.insert(folder.display().to_string());
            }
        }
        for (ledger, held) in ledgers {
            if held.iter().all(|folder| !pass.waiting.contains(folder)) {
                done.runs.insert(ledger);
            }
        }
        if done != before
            && let Err(err) = done.write(&self.state_dir)
        {
            tracing::warn!(%err, "could not write the agent history record");
        }
    }

    /// Deletes the history of every reviewer whose verdict is recorded, whichever
    /// verb or process recorded it, and again on later passes for a record that was
    /// too fresh or would not delete. Folders found gone are remembered.
    fn clear_decided_reviews(&self, state: &RunState, layout: &Layout, repo_name: &str) {
        let Some(history) = &self.history else {
            return;
        };
        let Some(run) = state.run.as_ref() else {
            return;
        };
        let mut done = crate::history::Done::read(&self.state_dir, &self.repo);
        let before = done.clone();
        let mut folders: Vec<(Option<String>, PathBuf)> = Vec::new();
        for task in state.tasks.values() {
            for attempt in &task.attempts {
                let decided = !attempt.reviews.is_empty()
                    && attempt
                        .gates
                        .iter()
                        .any(|gate| gate.gate == shprd_core::gate::REVIEW_GATE);
                if !decided {
                    continue;
                }
                for folder in shprd_git::history::review_folders(
                    layout,
                    repo_name,
                    &run.run_id,
                    &task.id,
                    attempt.n,
                ) {
                    if !done.folders.contains(&folder.display().to_string()) {
                        folders.push((Some(task.id.clone()), folder));
                    }
                }
            }
        }
        if folders.is_empty() {
            return;
        }
        let pass = history.clear(layout, repo_name, &folders);
        for cleared in &pass.cleared {
            let task = cleared.task.clone().unwrap_or_default();
            match (&cleared.result, cleared.event()) {
                (Ok(()), Some(event)) => self.record_cleanup(vec![event], &task),
                (Err(error), _) => {
                    tracing::warn!(%task, history = %cleared.found.describe(), %error, "a reviewer's history could not be deleted")
                }
                _ => {}
            }
        }
        for (_, folder) in &folders {
            if !pass.waiting.contains(folder) {
                done.folders.insert(folder.display().to_string());
            }
        }
        if done != before
            && let Err(err) = done.write(&self.state_dir)
        {
            tracing::warn!(%err, "could not write the agent history record");
        }
    }

    /// Deletes the session history of a reviewer's folders once its verdict is
    /// recorded and its tab is closed: the reviewer is done, and nothing reads that
    /// conversation again. A record written a moment ago is left for the sweep that
    /// follows the task's landing, which covers every attempt's reviewer folders.
    fn clear_review_history(&self, state: &RunState, task: &str, attempt: u32) {
        use shprd_core::settings::Loaded;

        let Some(history) = &self.history else {
            return;
        };
        let Some(run) = state.run.as_ref() else {
            return;
        };
        let Some(repo_name) = self
            .repo
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            return;
        };
        let on = Loaded::read(&self.home, Some(&self.repo))
            .map(|loaded| loaded.resolve(None).tasks().clear_history)
            .unwrap_or(true);
        if !on {
            return;
        }
        let layout = Layout::from_settings(&self.home, &self.repo);
        let folders: Vec<(Option<String>, PathBuf)> =
            shprd_git::history::review_folders(&layout, &repo_name, &run.run_id, task, attempt)
                .into_iter()
                .map(|folder| (Some(task.to_string()), folder))
                .collect();
        for cleared in history.clear(&layout, &repo_name, &folders).cleared {
            match (&cleared.result, cleared.event()) {
                (Ok(()), Some(event)) => self.record_cleanup(vec![event], task),
                (Err(error), _) => {
                    tracing::warn!(task, history = %cleared.found.describe(), %error, "a reviewer's history could not be deleted")
                }
                _ => {}
            }
        }
    }

    /// One run-wide card for the coordinator about a removal that kept failing.
    ///
    /// It is the engine's own, so it is operational (the coordinator settles it)
    /// and never "For you". It hangs on the run rather than the task, because a
    /// finished task draws no card of its own.
    fn raise_clean_card(&self, failure: &clean::CleanFailure) {
        let body = clean::card_body(failure);
        if let Err(err) = self.commit(EventKind::Escalated {
            task: None,
            body,
            default_action: String::from(
                "shprd tries the cleanup again on every pass; free the path (stop what holds it) or remove it by hand, then `shprd janitor --apply`",
            ),
        }) {
            tracing::warn!(%err, "the card for a failed cleanup could not be recorded");
        }
    }

    /// With a forge, brings the local copy of the run's target branch back to
    /// origin's, so a landing that once moved it on its own is undone and the
    /// local ref never stays apart from the remote's.
    fn realign_integration(&self, state: &RunState) {
        if self.local {
            return;
        }
        let Some(run) = state.run.as_ref() else {
            return;
        };
        let Some(repo_name) = self
            .repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            return;
        };
        let layout = Layout::from_settings(&self.home, &self.repo);
        let Ok(Some(_lock)) = integrate::try_lock_run_in(&layout, &repo_name, &run.run_id) else {
            return;
        };
        // The idle sweep has just let go of the worktree, so the branch is
        // free to move unless the person has it checked out.
        let repo = self.repo.clone();
        let outcome = integrate::realign_outcome(&repo, &run.base_branch, |host| {
            shprd_git::land::gh_authed(&repo, host)
        });
        if outcome == integrate::Realign::Moved {
            tracing::warn!(branch = %run.base_branch, "moved the local branch back to the remote's copy");
        }
        for kind in diverged_events(&run.base_branch, &outcome, state) {
            let told = match &kind {
                EventKind::Escalated {
                    body,
                    default_action,
                    ..
                } => Some(shprd_views::news::run_wide_line(body, default_action)),
                _ => None,
            };
            if let Ok(seq) = self.commit(kind)
                && let Some(line) = told
            {
                self.notify(Some(seq));
                self.tell_coordinator(state, &line);
            }
        }
    }

    /// Acts on a release pull request the board is holding back.
    ///
    /// Conflicts get a sync of the target into the release branch through the
    /// reviewed path when the strategy is `merge`, and news otherwise; failing
    /// checks get news naming the failing jobs. Neither raises a card, and
    /// nothing is forced or pushed to the target. A line is told once per state:
    /// what was told last is kept beside the log, and a clean pass forgets it.
    fn release_pass(&self, state: &RunState) {
        use crate::release::{self, Verdict};
        use shprd_core::settings::SyncStrategy;

        if self.local || crate::snapshot::integration_pr(state).is_none() {
            return;
        }
        let Some(run) = state.run.as_ref() else {
            return;
        };
        let memory = self.state_dir.join("release-news");
        let settings = release::settings(Some(&self.home), &self.repo);
        let Ok(Some(pr)) = self.forge().find_open(&run.integration_branch) else {
            return;
        };
        let Ok(verdict) = release::judge(self.forge(), pr.number, &settings) else {
            return;
        };
        let target = if settings.target.is_empty() {
            run.base_branch.clone()
        } else {
            settings.target.clone()
        };
        match &verdict {
            Verdict::Ready { .. } => {
                let _ = std::fs::remove_file(&memory);
                return;
            }
            Verdict::Pending => return,
            Verdict::Conflicts if settings.sync == SyncStrategy::Merge => {
                if self.sync_release(state, &target) {
                    return;
                }
            }
            Verdict::Conflicts | Verdict::Failing(_) => {}
        }
        let Some((key, line)) =
            release::news(&verdict, &run.integration_branch, &target, settings.sync)
        else {
            return;
        };
        if std::fs::read_to_string(&memory).is_ok_and(|told| told == key) {
            return;
        }
        let line = shprd_views::news::run_wide_line(
            &line,
            "it is not the person's until it is clean and green",
        );
        let Some(desk) = &self.news else {
            return;
        };
        let Some(pane) = desk.coordinator.pane(state) else {
            return;
        };
        match desk.coordinator.tell(&pane, &line) {
            Ok(()) => {
                let _ = std::fs::create_dir_all(&self.state_dir);
                let _ = std::fs::write(&memory, key);
            }
            Err(reason) => {
                tracing::warn!(%reason, "release news could not be told to the coordinator");
            }
        }
    }

    /// Merges `target` into the release branch and pushes the branch (never
    /// forced, never the target). True when the branch moved, so the forge is
    /// asked again; false when there was nothing to merge, it conflicted, or
    /// the worktree was busy, and the coordinator must be told instead.
    fn sync_release(&self, state: &RunState, target: &str) -> bool {
        use shprd_git::sync::{self, SyncOutcome};

        let Some(run) = state.run.as_ref() else {
            return false;
        };
        let Some(repo_name) = self
            .repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            return false;
        };
        let layout = Layout::from_settings(&self.home, &self.repo);
        let Ok(Some(_lock)) = integrate::try_lock_run_in(&layout, &repo_name, &run.run_id) else {
            return false;
        };
        let Ok(worktree) = integrate::open_integration_branch(
            &self.repo,
            &layout,
            &repo_name,
            &run.run_id,
            &run.integration_branch,
            target,
        ) else {
            return false;
        };
        let moved = match sync::sync_base(&worktree, target) {
            Ok(SyncOutcome::Merged { base_sha, int_sha }) => {
                let pushed = Git::new(&worktree.path)
                    .with_settings_push_timeout(&self.home, &self.repo)
                    .push_branch(&[], sync::REMOTE, "HEAD", &run.integration_branch)
                    .is_ok();
                if self
                    .commit(EventKind::BaseSynced { base_sha, int_sha })
                    .is_err()
                {
                    tracing::warn!("could not record the release sync");
                }
                pushed
            }
            Ok(SyncOutcome::UpToDate { .. }) | Err(_) => false,
        };
        if let Err(err) = integrate::release_integration(&worktree) {
            tracing::warn!(%err, "could not detach the integration worktree");
        }
        moved
    }

    /// Tells the coordinator one line of news about the run itself, when a news
    /// desk is wired and a coordinator is reachable. A host that refuses the
    /// write is logged; the card stays on the board for the coordinator's next
    /// look.
    fn tell_coordinator(&self, state: &RunState, line: &str) {
        let Some(desk) = &self.news else {
            return;
        };
        let Some(pane) = desk.coordinator.pane(state) else {
            return;
        };
        if let Err(reason) = desk.coordinator.tell(&pane, line) {
            tracing::warn!(%reason, "a run-wide card could not be told to the coordinator");
        }
    }

    /// Detaches the run's `_int` worktree when a command left it on the
    /// integration branch and no landing is pending, so the person can `git
    /// switch` to that branch in their own checkout.
    ///
    /// A run whose integration branch is shprd's own `<namespace><run>/int` is
    /// left alone: no person's checkout wants that branch, and the commands
    /// that open it expect it attached.
    ///
    /// The sweep takes the run's integration lock without waiting, because the
    /// worktree it is looking at is the one every other verb writes: a clean
    /// worktree sitting on the branch is also what a landing looks like between
    /// its own open and its merge, and detaching `HEAD` then would land the work
    /// on a detached head while the branch never moved. A landing, a sync, a gate
    /// or an approval that holds the lock is therefore left alone, and the next
    /// idle pass releases the branch after it.
    fn release_idle_integration(&self, state: &RunState) {
        let Some(run) = state.run.as_ref() else {
            return;
        };
        let Some(repo_name) = self
            .repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            return;
        };
        let layout = Layout::from_settings(&self.home, &self.repo);
        if run.integration_branch == layout.branch_name(&run.run_id, "int") {
            return;
        }
        // Held for exactly the detach: a verb that starts between the check and
        // the switch waits for it, and one already running makes this a no-op.
        let _lock = match integrate::try_lock_run_in(&layout, &repo_name, &run.run_id) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                tracing::debug!(run = %run.run_id, "a verb holds the integration lock, so the idle sweep left the worktree alone");
                return;
            }
            Err(err) => {
                tracing::warn!(%err, "could not take the integration lock for the idle sweep");
                return;
            }
        };
        let path = layout.path(&repo_name, &run.run_id, "_int");
        if integrate::release_if_held(&path) {
            tracing::debug!(path = %path.display(), "released the integration worktree");
        }
    }

    /// Puts a card in front of a person for every review that has been out for
    /// [`shprd_core::review::STUCK_AFTER_MS`] without a verdict.
    ///
    /// The card is an answerable ask, like the one a spent review raises: its
    /// `review again` closes the reviewer and starts a new one. A request that
    /// already has a card since it was made is not raised again.
    pub fn watch_reviews(&self, now_ms: u64) {
        // A reviewer out of quota is moved on first, so a review that has just
        // been handed to the next reviewer is not also a stuck one.
        if let Some(switch) = &self.switch_reviewers {
            for outcome in switch(&self.repo) {
                self.report_switch(outcome);
            }
        }
        let Ok((state, events)) = ledger::load(&self.repo) else {
            return;
        };
        for stuck in shprd_core::review::stuck_reviews(
            &state,
            &events,
            now_ms,
            shprd_core::review::STUCK_AFTER_MS,
        ) {
            // A reviewer still working is no card; one gone or idle is started
            // again by shprd itself. Only a reviewer that cannot be restarted
            // is a question, and the card reaches the coordinator first.
            if let Some(probe) = &self.probe_stuck
                && probe(&self.repo, &stuck.task, stuck.attempt, &stuck.reviewer)
                    != StuckVerdict::Dead
            {
                continue;
            }
            let text = shprd_core::review::stuck_body(
                &stuck.task,
                stuck.attempt,
                &stuck.reviewer,
                stuck.minutes,
            );
            if let Err(err) = self.raise_card(
                &stuck.task,
                &stuck.ask,
                &text,
                shprd_core::review::stuck_options(),
            ) {
                tracing::warn!(task = %stuck.task, %err, "the card for a stuck review could not be recorded");
            }
        }
    }

    /// Puts a review that no reviewer can take in front of the person, once.
    ///
    /// A switch to the next reviewer needs no card: the log and the task's card
    /// already say it. Only a review with no reviewer left is a question, and it
    /// is the same answerable card a stuck review raises, so `review again` and
    /// `drop it` mean what they always do.
    fn report_switch(&self, outcome: shprd_core::review::ReviewSwitch) {
        let (task, attempt, why, ended) = match outcome {
            shprd_core::review::ReviewSwitch::NoneLeft { task, attempt, why } => {
                (task, attempt, why, None)
            }
            shprd_core::review::ReviewSwitch::Ended {
                task,
                attempt,
                reviewer,
                cut_off,
            } => (task, attempt, String::new(), Some((reviewer, cut_off))),
            shprd_core::review::ReviewSwitch::Switched { .. } => return,
        };
        let Ok((state, _)) = ledger::load(&self.repo) else {
            return;
        };
        let Some(request) = state
            .tasks
            .get(&task)
            .and_then(|task| task.latest_attempt())
            .and_then(|current| current.reviews.last())
        else {
            return;
        };
        let prefix = format!("{}{attempt}-", shprd_core::review::STUCK_ASK_PREFIX);
        let own: Vec<_> = state
            .asks
            .values()
            .filter(|ask| ask.task == task && ask.id.starts_with(&prefix))
            .collect();
        // A card still waiting is the one question; an answered one that led
        // nowhere (the retry was refused too) is asked again.
        if own
            .iter()
            .any(|ask| ask.raised_seq > request.seq && ask.answer.is_none())
        {
            return;
        }
        let (text, options) = match &ended {
            Some((reviewer, cut_off)) => {
                // A second end on the same attempt is a loop that cannot
                // succeed: the card no longer offers the same reviewer again.
                let repeat = own.iter().any(|ask| {
                    ask.text.contains(shprd_core::review::ENDED_PHRASE)
                        || ask.text.contains(shprd_core::review::CUT_OFF_PHRASE)
                });
                (
                    shprd_core::review::ended_body(&task, attempt, reviewer, repeat, *cut_off),
                    shprd_core::review::ended_options(repeat),
                )
            }
            None => (
                shprd_core::review::none_left_body(&task, attempt, &why),
                shprd_core::review::stuck_options(),
            ),
        };
        let id = shprd_core::review::stuck_ask(attempt, own.len() + 1);
        if let Err(err) = self.raise_card(&task, &id, &text, options) {
            tracing::warn!(%task, %err, "the card for a review with no reviewer left could not be recorded");
        }
    }

    /// Counts this pass's failures against the last one's, and asks a person
    /// once a step has failed the same way three passes in a row.
    ///
    /// A step that keeps failing is the person's to fix — a task whose scope
    /// overlaps another's, an integration branch nobody made — so the run is
    /// right to stop, and wrong to say so only in a terminal. The first two
    /// passes are warnings, because a host that was busy or a worktree another
    /// writer held clears itself; the third is a card, recorded once, naming the
    /// error and the verb that fixes it.
    fn record_failures(&self, report: &TickReport, held: &BTreeSet<(String, String)>) {
        let previous = pass::Failures::read(&self.state_dir, &self.repo);
        let failures = pass::Failures::next_at(
            previous.as_ref(),
            report,
            &self.repo,
            SystemClock.now_ms(),
            held,
        );
        for run in &failures.runs {
            // Only on the pass that reached the count: the record carries the
            // count forward, so a card written every pass after it would bury
            // the log in the same decision.
            if run.passes != pass::REPEATS_BEFORE_A_CARD {
                continue;
            }
            if run.task.is_empty() && run.step == "host" {
                if let Err(err) = self.escalate_host_unknown() {
                    tracing::warn!(%err, "the card for an unreadable host could not be recorded");
                }
                continue;
            }
            if let Err(err) = self.escalate_repeated_failure(run) {
                tracing::warn!(task = %run.task, step = %run.step, %err, "the card for a repeated failure could not be recorded");
            }
        }
        if let Err(err) = failures.write(&self.state_dir) {
            tracing::warn!(%err, "could not write the repeated-failure record");
        }
    }

    /// Puts a host that cannot be asked in front of a person, once: a run-wide
    /// card, closed by [`Self::clear_host_cards`] when the host answers.
    fn escalate_host_unknown(&self) -> Result<(), String> {
        let seq = self.commit(EventKind::Escalated {
            task: None,
            body: format!("{HOST_CARD_PREFIX}{HOST_UNKNOWN}"),
            default_action: String::from(
                "shprd keeps asking the host every pass and closes this card when it answers",
            ),
        })?;
        self.notify(Some(seq));
        Ok(())
    }

    /// Keeps the run-wide card for a desktop layout upgrade that met a clash.
    ///
    /// The service's start wrote what it found ([`LayoutUpdate`]); a clash it may
    /// not resolve is put in front of the person once, naming each clash and the
    /// command that applies the update. A card with the same words is never raised
    /// twice, dismissed or not, and a card whose clashes are gone (or changed) is
    /// closed.
    fn layout_cards(&self, state: &RunState) {
        let record = LayoutUpdate::read(&self.state_dir);
        let wanted = record.as_ref().and_then(LayoutUpdate::card_body);
        let ours = |escalation: &&shprd_core::state::Escalation| {
            escalation.task.is_none()
                && !escalation.by_agent
                && escalation.body.starts_with(layout_update::CARD_PREFIX)
        };
        for escalation in state.escalations.iter().filter(ours) {
            if wanted.as_deref() != Some(escalation.body.as_str())
                && !state.dismissed_needs.contains(&escalation.seq)
                && let Err(err) = self.commit(EventKind::NeedDismissed {
                    need: escalation.seq,
                })
            {
                tracing::warn!(%err, "could not close the layout card");
            }
        }
        let Some(body) = wanted else {
            return;
        };
        if state
            .escalations
            .iter()
            .filter(ours)
            .any(|e| e.body == body)
        {
            return;
        }
        match self.commit(EventKind::Escalated {
            task: None,
            body,
            default_action: String::from(
                "shprd keeps the layout as it is and checks again at the next start",
            ),
        }) {
            Ok(seq) => self.notify(Some(seq)),
            Err(err) => tracing::warn!(%err, "the layout card could not be recorded"),
        }
    }

    /// Closes the host card once the host has answered.
    fn clear_host_cards(&self, state: &RunState) {
        for escalation in state.escalations.iter().filter(|escalation| {
            escalation.task.is_none()
                && !escalation.by_agent
                && escalation.body.starts_with(HOST_CARD_PREFIX)
                && !state.dismissed_needs.contains(&escalation.seq)
        }) {
            if let Err(err) = self.commit(EventKind::NeedDismissed {
                need: escalation.seq,
            }) {
                tracing::warn!(%err, "could not close the host card");
            }
        }
    }

    /// The failures already put in front of a person, as `(task, step)`.
    ///
    /// A step that has failed the same way three passes running is a card once:
    /// the record carries the count forward, so every pass after the third would
    /// write the same card into the log again. The escalation itself is drawn
    /// from the first card, and it leaves the board when the step stops failing
    /// — which is what [`shprd_views::cards`] reads off the log.
    fn quiet_failures(&self, state: &RunState) -> BTreeSet<(String, String)> {
        let Some(failures) = pass::Failures::read(&self.state_dir, &self.repo) else {
            return BTreeSet::new();
        };
        failures
            .runs
            .iter()
            .filter(|run| run.passes >= pass::REPEATS_BEFORE_A_CARD)
            .filter(|run| {
                let marker =
                    repeated_failure_prefix(&run.task, &run.step, attempt_of(state, &run.task));
                state.escalations.iter().any(|escalation| {
                    escalation.task.as_deref() == Some(run.task.as_str())
                        && escalation.body.starts_with(&marker)
                })
            })
            .map(|run| (run.task.clone(), run.step.clone()))
            .collect()
    }

    /// Puts a step that keeps failing in front of a person, once.
    ///
    /// The body begins with [`repeated_failure_prefix`], which [`Self::quiet_failures`]
    /// compares, so one run of failures costs one card rather than one every
    /// fifteen seconds. It names the step and the error, and what the person has
    /// to do: shprd cannot narrow a scope or make a branch for them.
    fn escalate_repeated_failure(&self, run: &pass::FailureRun) -> Result<(), String> {
        let state = ledger::load(&self.repo).map(|(state, _)| state).ok();
        let attempt = state
            .as_ref()
            .map_or(0, |state| attempt_of(state, &run.task));
        let marker = repeated_failure_prefix(&run.task, &run.step, attempt);
        let told = state.is_some_and(|state| {
            state.escalations.iter().any(|escalation| {
                escalation.task.as_deref() == Some(run.task.as_str())
                    && escalation.body.starts_with(&marker)
            })
        });
        if told {
            return Ok(());
        }
        let error = run.error.lines().next().unwrap_or_default().trim();
        // The card for a review with no reviewer left is already raised, in
        // plain words, by the review step itself.
        if error.contains(shprd_core::review::NO_REVIEWER_LEFT) {
            return Ok(());
        }
        let seq = self.commit(EventKind::Escalated {
            task: Some(run.task.clone()),
            body: format!("{marker}{error}"),
            default_action: repeated_failure_action(&run.step, error, &self.state_dir),
        })?;
        self.notify(Some(seq));
        Ok(())
    }

    /// Writes what this pass did where `shprd status` and `GET /api/state` read
    /// it.
    ///
    /// The log is the record and this is its mirror for the people looking at
    /// the run: a state directory that cannot be written is a warning, never a
    /// failed pass.
    fn record(&self, last: &pass::LastPass) {
        if let Err(err) = last.write(&self.state_dir) {
            tracing::warn!(%err, "could not write the last pass's outcome");
        }
    }

    /// Makes sure every live task worktree excludes shprd's own state.
    ///
    /// [`shprd_git::worktree::create`] writes the exclusions when it makes a
    /// worktree, but a run that predates that (or a worktree a human restored)
    /// has none, and its brief promises the worker that `.shprd/` and `.dagr/`
    /// are already ignored. A failure is a warning, never a failed pass: the
    /// work in the task matters more than a tidy `git status`.
    fn repair_worktree_excludes(&self, state: &RunState) {
        for ((kind, name), record) in state.resources.iter() {
            if *kind != ResourceKind::Worktree || record.status != ResourceStatus::Live {
                continue;
            }
            let path = Path::new(name);
            if !path.is_dir() {
                continue;
            }
            if let Err(err) = shprd_git::worktree::ensure_state_excluded(path) {
                tracing::warn!(%err, worktree = %path.display(), "could not exclude shprd's state in the worktree");
            }
        }
    }

    /// Whether the settings name a reviewer the engine may start.
    ///
    /// It is read every pass, like the worker fallback list, so setting a
    /// reviewer while the service runs takes effect on the next pass. The answer
    /// is a `reviewer` role that may review and names a program to run; the
    /// pre-M9 `[roster] reviewer` reaches the same answer through the settings'
    /// legacy layer. A settings file that cannot be read falls back to the
    /// config's own roster entry, so a broken file cannot switch review off.
    fn reviews_hand_ins(&self) -> bool {
        match shprd_core::settings::Loaded::read(&self.home, Some(&self.repo)) {
            Ok(loaded) => loaded.resolve(None).role("reviewer").is_some_and(|role| {
                // A reviewer list kept under `agents` alone is a reviewer too.
                role.may_review()
                    && role
                        .lines()
                        .iter()
                        .any(|line| !line.agent.trim().is_empty())
            }),
            Err(_) => self.config.roster.reviewer.is_some(),
        }
    }

    /// The config this pass runs under, and how long the loop should wait before
    /// the next one.
    ///
    /// See [`pass_config`] for what is read and why, and what the interval means.
    fn pass_config(&self) -> (Config, Option<u64>) {
        pass_config(&self.home, &self.repo, &self.config)
    }

    /// The tasks whose reviewer's findings file has settled and may be decided.
    ///
    /// The reviewer runs outside the repository and cannot record anything: it
    /// writes `findings.json` and stops. The file is the service's to read, and a
    /// file younger than [`shprd_core::review::FINDINGS_SETTLE`] may still be
    /// being written, so only a settled one is offered to the planner.
    fn settled_findings(&self, state: &RunState) -> BTreeSet<String> {
        let Some(run) = state.run.as_ref() else {
            return BTreeSet::new();
        };
        let layout = Layout::from_settings(&self.home, &self.repo);
        let reviews = layout.reviews_root();
        state
            .tasks
            .values()
            .filter(|task| {
                let Some(attempt) = tick::awaiting_verdict(task) else {
                    return false;
                };
                let path =
                    shprd_core::review::findings_path(&reviews, &run.run_id, &task.id, attempt);
                shprd_core::review::settled_since(&path, review_requested_at(task)).is_some()
            })
            .map(|task| task.id.clone())
            .collect()
    }

    /// The tasks whose findings file was modified after an unreadable one was
    /// escalated: the reviewer fixed its own mistake, so the file is read again.
    fn rewritten_findings(&self, state: &RunState) -> BTreeSet<String> {
        let Some(run) = state.run.as_ref() else {
            return BTreeSet::new();
        };
        let layout = Layout::from_settings(&self.home, &self.repo);
        let reviews = layout.reviews_root();
        state
            .tasks
            .values()
            .filter(|task| {
                let Some(attempt) = tick::awaiting_verdict(task) else {
                    return false;
                };
                let Some(escalated_ms) = tick::invalid_findings_escalated_at(state, task) else {
                    return false;
                };
                let path =
                    shprd_core::review::findings_path(&reviews, &run.run_id, &task.id, attempt);
                shprd_core::review::settled_since(&path, review_requested_at(task))
                    .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                    .is_some_and(|since| since.as_millis() > u128::from(escalated_ms))
            })
            .map(|task| task.id.clone())
            .collect()
    }

    /// Brings each passed task whose base moved onto the current base, by itself.
    ///
    /// The Sync a person used to confirm: other tasks landed since this one
    /// was reviewed, so its branch is behind. In the task's own worktree the
    /// base is merged into the branch. A clean merge then has the repository's
    /// checks run on the result: green, and the review is re-pinned to it when
    /// only the base came in (the pass's next step); red, and the task is sent
    /// back as a failed `ci` gate carrying the failing command's output. A merge
    /// that clashes, or that changed the task's own lines, is undone and recorded
    /// as a landing clash with the files and the commits that landed in between,
    /// so the planner sends it to a worker for just that. Nobody is asked.
    /// Returns whether anything was recorded.
    fn update_ready_tasks(&self, state: &RunState) -> bool {
        let Some(run) = state.run.as_ref() else {
            return false;
        };
        let Some(repo_name) = self
            .repo
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            return false;
        };
        let layout = Layout::from_settings(&self.home, &self.repo);
        let target = self.update_target(run);
        let mut any = false;
        // An accepted task waiting behind the head of the landing queue keeps
        // the commit it was accepted at: it is brought onto the base when its
        // turn comes, after the tasks before it have landed, so only one
        // task's checks run at a time.
        let queue = shprd_core::tick::landing_queue(state, &shprd_core::tick::Facts::default());
        for task in state.tasks.values() {
            if queue.iter().skip(1).any(|id| *id == task.id) {
                continue;
            }
            // Not while a landing of this very task holds it.
            let Ok(Some(_land)) = integrate::try_lock_land_in(&layout, &repo_name, &task.id) else {
                continue;
            };
            any |= self.update_if_behind(state, task, &target).unwrap_or(false);
        }
        any
    }

    /// Warns each running task whose branch would now clash with the base.
    ///
    /// When the base moves (a task landed), every task still being worked on is
    /// trial-merged against it with no worktree touched and the result logged.
    /// A clashing one gets one message in its live session naming the files and
    /// the commits that landed, asking it to merge the base in and carry on,
    /// and the warning is recorded so the board shows it. A clean one is left
    /// alone, a task that already reported is left to the landing's own clash
    /// handling, and a landing is warned about at most once per task.
    fn warn_running_clashes(&self, state: &RunState) {
        let (Some(run), Some(source)) = (state.run.as_ref(), self.fallback.as_ref()) else {
            return;
        };
        let running: Vec<&Arc<Task>> = state
            .tasks
            .values()
            .filter(|task| task.status == TaskStatus::Working)
            .filter(|task| {
                task.latest_attempt()
                    .is_some_and(|a| a.report.is_none() && !a.stopped)
            })
            .collect();
        if running.is_empty() {
            return;
        }
        let base_name = self.update_target(run);
        let base_ref = shprd_git::sync::freshest_base(&Git::new(&self.repo), &base_name);
        let Ok(base_sha) = Git::new(&self.repo).rev_parse(&format!("{base_ref}^{{commit}}")) else {
            return;
        };
        let events = ledger::load(&self.repo)
            .map(|(_, events)| events)
            .unwrap_or_default();
        for task in running {
            let Some(attempt) = task.latest_attempt() else {
                continue;
            };
            let key = format!("{}|{}", self.repo.display(), task.id);
            if clash_checked()
                .lock()
                .is_ok_and(|seen| seen.get(&key) == Some(&base_sha))
            {
                continue;
            }
            let warned = events.iter().any(|event| {
                matches!(&event.kind, EventKind::BaseClashWarned { task: t, base_sha: b, .. }
                    if *t == task.id && *b == base_sha)
            });
            let worktree = PathBuf::from(&attempt.worktree);
            let outcome =
                shprd_git::update::trial_clash(&self.repo, &worktree, &attempt.branch, &base_ref);
            let remember = |done: bool| {
                if done && let Ok(mut seen) = clash_checked().lock() {
                    seen.insert(key.clone(), base_sha.clone());
                }
            };
            let Some(outcome) = outcome else {
                tracing::warn!(task = %task.id, base = %base_name, "could not trial-merge the running task; will try again");
                continue;
            };
            let Some((files, landed)) = outcome else {
                tracing::info!(task = %task.id, base = %base_name, "running task merges cleanly with the new base");
                remember(true);
                continue;
            };
            if warned {
                remember(true);
                continue;
            }
            let text = clash_warning(&base_ref, &files, &landed);
            match source.nudge(&task.id, &attempt.agent, &text) {
                Ok(_) => {
                    tracing::info!(task = %task.id, base = %base_name, ?files, "running task would clash with the new base: warned");
                    let recorded = self.commit(EventKind::BaseClashWarned {
                        task: task.id.clone(),
                        attempt: attempt.n,
                        base_sha: base_sha.clone(),
                        files,
                    });
                    match recorded {
                        Ok(seq) => {
                            self.notify(Some(seq));
                            remember(true);
                        }
                        Err(err) => {
                            tracing::warn!(task = %task.id, %err, "could not record the clash warning")
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(task = %task.id, %err, "could not warn the running task; will try again");
                }
            }
        }
    }

    /// The branch a task lands onto: the base on a forge; locally the branch
    /// the person's own checkout is on, else the run's integration branch.
    fn update_target(&self, run: &shprd_core::state::RunInfo) -> String {
        if self.local {
            land::checkout_target(&self.repo, &run.integration_branch)
                .unwrap_or_else(|| run.integration_branch.clone())
        } else {
            run.base_branch.clone()
        }
    }

    /// Brings one passed task onto `base_name` when its branch is behind it.
    /// The caller holds the task's land lock. Returns whether the branch or the
    /// log changed, so a landing this pass waits for the next one (which
    /// re-pins the review to the merged head and lands it).
    ///
    /// `Err(DiskHeld)` says the update (or its checks) must wait for disk space:
    /// nothing was recorded, and a landing must wait too.
    fn update_if_behind(
        &self,
        state: &RunState,
        task: &Task,
        base_name: &str,
    ) -> Result<bool, DiskHeld> {
        if task.status != TaskStatus::Passed
            || task.pr.as_ref().is_some_and(|pr| pr.merged)
            || shprd_core::rules::ready_to_land(task).is_err()
        {
            return Ok(false);
        }
        let (Some(attempt), Some(reviewed)) = (
            task.latest_attempt(),
            shprd_core::rules::reviewed_head(task),
        ) else {
            return Ok(false);
        };
        let worktree = PathBuf::from(&attempt.worktree);
        let Ok(tip) = land::task_tip(&self.repo, &worktree, &attempt.branch) else {
            return Ok(false);
        };
        // A branch that moved after its review is the re-pin's to settle (or a
        // person's), never this step's.
        if !shprd_core::tick::same_commit(reviewed, &tip) || !worktree.is_dir() {
            return Ok(false);
        }
        let base_ref = shprd_git::sync::freshest_base(&Git::new(&self.repo), base_name);
        // A base that holds the task's own merge (the engine's, or one made on
        // the forge or by hand, squashed or not) is a landing to record, never
        // a clash with "work that landed after it".
        if let Some(outcome) = self.merged_into_base(task, &tip, &base_ref) {
            return match self.record_landed(
                &task.id,
                base_name,
                &tip,
                task.pr.as_ref().map(|pr| pr.number),
                outcome,
            ) {
                Ok(_) => Ok(true),
                Err(err) => {
                    tracing::warn!(task = %task.id, %err, "could not record the task's landing");
                    Ok(false)
                }
            };
        }
        // The merge and the checks it re-runs build in the task's worktree: they
        // wait for space like a start does, and run again once it is back.
        if self.disk_held().is_some() {
            return Err(DiskHeld);
        }
        let (config, _) = self.pass_config();
        let tasks = shprd_core::settings::Loaded::read(&self.home, Some(&self.repo))
            .map(|loaded| loaded.resolve(None).tasks())
            .ok();
        let check_timeout = tasks
            .as_ref()
            .map(|tasks| tasks.check_timeout_mins)
            .unwrap_or(shprd_core::settings::DEFAULT_CHECK_TIMEOUT_MINS);
        let one = Update {
            config: &config,
            state,
            task,
            worktree: &worktree,
            branch: &attempt.branch,
            base_name,
            base_ref: &base_ref,
            check_timeout: check_timeout_limit(check_timeout),
            generated_paths: tasks
                .as_ref()
                .map(|tasks| tasks.generated_paths.clone())
                .unwrap_or_default(),
            generated_command: tasks
                .map(|tasks| tasks.generated_command)
                .unwrap_or_default(),
        };
        match self.update_one(&one) {
            Ok(changed) => Ok(changed),
            Err(err) if err == NO_SPACE => Err(DiskHeld),
            Err(err) => {
                tracing::warn!(task = %task.id, %err, "could not bring the task onto the base");
                Ok(false)
            }
        }
    }

    /// How the task's work is already in `base_ref`, when it is: git sees its
    /// commits or its squashed change there, or the forge says its pull request
    /// merged at this very head.
    fn merged_into_base(
        &self,
        task: &Task,
        tip: &str,
        base_ref: &str,
    ) -> Option<shprd_core::event::LandOutcome> {
        let git = Git::new(&self.repo);
        if let Some(outcome) = land::work_in_base(&git, tip, base_ref, land::has_work(task)) {
            return Some(outcome);
        }
        let pr = task.pr.as_ref()?;
        if self.local {
            return None;
        }
        let status = self.forge().status(pr.number).ok()?;
        (status.merged && status.head_sha == tip)
            .then_some(shprd_core::event::LandOutcome::AlreadyMerged)
    }

    /// One task's update: merge, judge, record. See [`Self::update_ready_tasks`].
    fn update_one(&self, one: &Update<'_>) -> Result<bool, String> {
        use shprd_git::update::{TaskUpdate, update_task_branch};
        let (task, worktree, base_name, base_ref) =
            (one.task, one.worktree, one.base_name, one.base_ref);
        let outcome =
            update_task_branch(worktree, one.branch, base_ref).map_err(|err| err.to_string())?;
        match outcome {
            TaskUpdate::UpToDate => Ok(false),
            TaskUpdate::Conflict { files, landed } => {
                let mut why = String::from("The base moved and now clashes with this task.");
                match self.rebuild_generated_clash(one, &files) {
                    // The clash was only in generated files: rebuilt, checked
                    // and committed, so this task lands with no worker.
                    Ok(true) => return Ok(true),
                    Ok(false) => {}
                    // Out of disk is no clash's fault: retried once there is room.
                    Err(reason) if reason == NO_SPACE => return Err(reason),
                    Err(reason) => {
                        tracing::warn!(task = %task.id, %reason, "the clash in generated files could not be rebuilt; sending the task back");
                        why = format!(
                            "{why} The clash is only in generated files, but rebuilding them failed: {reason}"
                        );
                    }
                }
                self.record_update_clash(one, &files, &landed, &why)
            }
            TaskUpdate::Merged { from, head, .. } => {
                // The task's own lines changing under a clean merge is a change
                // nobody reviewed: undo it and send the task back for just that.
                let own_changed =
                    shprd_git::update::own_lines_changed(worktree, base_ref, &from, &head)
                        .unwrap_or(true);
                if own_changed {
                    Git::new(worktree)
                        .run(&["reset", "--hard", &from])
                        .map_err(|err| err.to_string())?;
                    let files = shprd_git::update::overlapping_files(worktree, &from, base_ref);
                    let landed = shprd_git::update::landed_since(worktree, &from, base_ref);
                    return self.record_update_clash(
                        one,
                        &files,
                        &landed,
                        "Bringing the base in changed this task's own lines.",
                    );
                }
                let failed = match self.run_update_checks(one)? {
                    UpdateChecks::Passed => return Ok(true),
                    UpdateChecks::Failed(failed) => failed,
                    // A check that ran out of disk failed for no code reason:
                    // undo the merge so the update, and its checks, run again
                    // once the space is back, and send nobody back for it.
                    UpdateChecks::NoSpace => {
                        tracing::warn!(task = %task.id, "the checks ran out of disk space; retrying once there is room");
                        Git::new(worktree)
                            .run(&["reset", "--hard", &from])
                            .map_err(|err| err.to_string())?;
                        return Err(String::from(NO_SPACE));
                    }
                };
                let attempt = task.attempts.last().map(|attempt| attempt.n).unwrap_or(1);
                let mut events = vec![EventKind::GateFailed {
                    task: task.id.clone(),
                    attempt,
                    gate: shprd_core::rules::CI_FAILED_GATE.to_string(),
                    findings: vec![shprd_core::event::Finding {
                        severity: shprd_core::event::Severity::Major,
                        title: format!(
                            "checks failed after bringing it up to date with {base_name}"
                        ),
                        location: None,
                        detail: check_failure_detail(&failed, base_name),
                    }],
                    source: None,
                }];
                if self.redo_follows(one.state, task) {
                    events.push(EventKind::Escalated {
                        task: Some(task.id.clone()),
                        body: format!(
                            "{}: its checks failed once brought up to date; it is being redone",
                            task.id
                        ),
                        default_action: String::from("redo the task on top of the latest"),
                    });
                }
                let seqs = self.commit_all(events)?;
                self.notify(seqs.last().copied());
                Ok(true)
            }
        }
    }

    /// Resolves a clash that is only in generated files, when the repository
    /// names them (`tasks.generated_paths`) and the command that rebuilds them
    /// (`tasks.generated_command`): the base's side is taken, the command runs,
    /// the result is committed and the repository's checks rerun on it.
    ///
    /// `Ok(false)` when it does not apply (nothing set, or the clash is also in
    /// other files); `Ok(true)` when the branch was rebuilt, passed its checks
    /// and its review is re-pinned to the new head; `Err(reason)` when the
    /// rebuild or the checks failed (the branch is back where it was), and the
    /// caller hands the clash to the normal handling with that reason. A check
    /// that ran out of disk is `Err(NO_SPACE)`.
    fn rebuild_generated_clash(&self, one: &Update<'_>, files: &[String]) -> Result<bool, String> {
        use shprd_git::update::{GeneratedRebuild, GeneratedUpdate, rebuild_generated_clash};
        let task = one.task;
        let cache_env = match one.state.run.as_ref() {
            Some(run) => self.build_cache_env(&run.run_id, one.worktree, &task.id),
            None => Vec::new(),
        };
        let rebuild = GeneratedRebuild {
            globs: &one.generated_paths,
            command: &one.generated_command,
            timeout: one.check_timeout,
            env: &cache_env,
        };
        let outcome =
            rebuild_generated_clash(one.worktree, one.branch, one.base_ref, files, &rebuild)
                .map_err(|err| err.to_string())?;
        let (from, head) = match outcome {
            GeneratedUpdate::NotApplicable => return Ok(false),
            GeneratedUpdate::Failed { reason } => return Err(reason),
            GeneratedUpdate::Rebuilt { from, head } => (from, head),
        };
        let undo = |why: String| -> String {
            match Git::new(one.worktree).run(&["reset", "--hard", &from]) {
                Ok(_) => why,
                Err(err) => format!("{why} (and the branch could not be put back: {err})"),
            }
        };
        // The task's own lines must be what was reviewed: only generated files
        // may differ from the review.
        let except = one.generated_paths.clone();
        let unchanged = shprd_git::changed::only_base_merged_since_except(
            one.worktree,
            one.base_ref,
            &from,
            &head,
            &except,
        )
        .unwrap_or(false);
        if !unchanged {
            return Err(undo(String::from(
                "bringing the base in changed lines of the task outside the generated files",
            )));
        }
        match self.run_update_checks(one) {
            Ok(UpdateChecks::Passed) => {}
            Ok(UpdateChecks::NoSpace) => {
                undo(String::new());
                return Err(String::from(NO_SPACE));
            }
            Ok(UpdateChecks::Failed(failed)) => {
                return Err(undo(format!(
                    "the checks failed on the rebuilt result: `{}` failed:\n{}",
                    failed.command, failed.output_tail
                )));
            }
            Err(err) => return Err(undo(err)),
        }
        // The review saw the task's own lines and they are unchanged: it stands
        // for the new head.
        let attempt = task.attempts.last().map(|attempt| attempt.n).unwrap_or(1);
        let seq = self
            .commit(EventKind::ReviewRepinned {
                task: task.id.clone(),
                attempt,
                from: from.clone(),
                head: head.clone(),
            })
            .map_err(|err| undo(format!("could not record the new head: {err}")))?;
        self.notify(Some(seq));
        Ok(true)
    }

    /// Runs the repository's checks on the task's worktree as it is: the gate
    /// commands, then the tests of each crate the task changed, so a change that
    /// breaks its own crate's tests does not reach the base on fmt and lint alone.
    fn run_update_checks(&self, one: &Update<'_>) -> Result<UpdateChecks, String> {
        let (task, worktree, base_ref) = (one.task, one.worktree, one.base_ref);
        let cache_env = match one.state.run.as_ref() {
            Some(run) => self.build_cache_env(&run.run_id, worktree, &task.id),
            None => Vec::new(),
        };
        let mut commands = one.config.gates.worker.clone();
        let changed = shprd_git::changed::changed_paths(worktree, base_ref, "HEAD")
            .map_err(|err| format!("could not list the changed files: {err}"))?;
        commands.extend(shprd_git::gate::changed_crate_tests(
            worktree, base_ref, &changed,
        ));
        let run = shprd_git::gate::run_gate(worktree, &commands, one.check_timeout, &cache_env);
        if run.passed {
            return Ok(UpdateChecks::Passed);
        }
        let Some(failed) = run.steps.iter().rfind(|step| step.exit_code != Some(0)) else {
            return Ok(UpdateChecks::Passed);
        };
        if crate::disk::is_no_space(&failed.output_tail) {
            return Ok(UpdateChecks::NoSpace);
        }
        Ok(UpdateChecks::Failed(failed.clone()))
    }

    /// Records an update that clashed as the landing-clash gate the planner
    /// sends back on, naming the files and the commits that landed in between.
    fn record_update_clash(
        &self,
        one: &Update<'_>,
        files: &[String],
        landed: &[String],
        why: &str,
    ) -> Result<bool, String> {
        let task = one.task;
        let attempt = task.attempts.last().map(|attempt| attempt.n).unwrap_or(1);
        let mut finding = land::conflict_finding(one.base_name, files);
        if !landed.is_empty() {
            finding.detail = format!(
                "{why} Resolve only what clashes, keeping both sides' work. Landed on {} in \
                 between:\n{}\n\n{}",
                one.base_name,
                landed.join("\n"),
                finding.detail
            );
        }
        let mut events = vec![EventKind::GateFailed {
            task: task.id.clone(),
            attempt,
            gate: shprd_core::rules::LANDING_CONFLICT_GATE.to_string(),
            findings: vec![finding],
            source: None,
        }];
        if self.redo_follows(one.state, task) {
            events.push(EventKind::Escalated {
                task: Some(task.id.clone()),
                body: land::conflict_words(&task.id),
                default_action: String::from("redo the task on top of the latest"),
            });
        }
        let seqs = self.commit_all(events)?;
        self.notify(seqs.last().copied());
        // A pull request opened for the old head can never merge: closed, as a
        // landing that finds the clash does; the new attempt opens its own.
        if let Some(pr) = task.pr.as_ref().filter(|pr| !pr.merged)
            && !self.local
            && self
                .forge()
                .close(pr.number, &stale_pr_comment(&task.id))
                .is_ok()
        {
            self.record_pr_closed(&task.id, pr.number);
        }
        Ok(true)
    }

    /// Moves the reviewed commit of each passed task whose branch only merged
    /// the integration branch since its review, and records that it did.
    ///
    /// The commits after the review must all be merges and the task's diff
    /// against the integration branch must be unchanged
    /// ([`shprd_git::changed::only_base_merged_since`]); anything else, or a git
    /// read that fails, leaves the task held for a new review. Returns whether
    /// anything was recorded.
    fn repin_unchanged(&self, state: &RunState) -> bool {
        let mut any = false;
        for task in state.tasks.values().filter(|task| {
            task.status == TaskStatus::Passed || shprd_core::rules::accepted_after_failure(task)
        }) {
            let Some(kind) = repin_event(&self.repo, self.local, state, task) else {
                continue;
            };
            match self.commit(kind) {
                Ok(_) => any = true,
                Err(err) => tracing::warn!(task = %task.id, %err, "could not re-pin the review"),
            }
        }
        any
    }

    /// The branch tips of the tasks that could land, and the ones of those that
    /// must not land at their tip ([`read_tips`]); an unreadable tip is told to
    /// the coordinator once.
    fn tips_and_moved(&self, state: &RunState) -> (BTreeMap<String, String>, BTreeSet<String>) {
        let read = read_tips(&self.repo, state);
        for (task, reason) in &read.unreadable {
            self.tell_unreadable_tip(state, task, reason);
        }
        (read.tips, read.moved)
    }

    /// Tells the coordinator, once per task for this process, that a land is
    /// held because the task's branch tip cannot be read.
    fn tell_unreadable_tip(&self, state: &RunState, task: &str, reason: &str) {
        static TOLD: std::sync::OnceLock<std::sync::Mutex<BTreeSet<String>>> =
            std::sync::OnceLock::new();
        let told = TOLD.get_or_init(Default::default);
        let first = told
            .lock()
            .map(|mut set| set.insert(format!("{}:{task}", self.repo.display())))
            .unwrap_or(false);
        tracing::warn!(task, reason, "branch tip unreadable; the land is held");
        if first {
            self.tell_coordinator(
                state,
                &format!(
                    "{task} is held from landing: its worktree's branch tip cannot be read ({reason}). It lands once the tip reads and matches the reviewed commit."
                ),
            );
        }
    }

    /// The queued tasks that wait for a running task because both are likely to
    /// change the same files (`tasks.overlap_files`), each with the task and the
    /// files, and one line of news per pair to the coordinator.
    ///
    /// A task waited on is one that is working, ready or merging and whose agent
    /// has not been quiet for [`shprd_views::news::QUIET_MS`]: a task that is
    /// stalled, stopped, failed, dropped or landed will not land soon, so nothing
    /// waits on it.
    fn file_overlaps(
        &self,
        state: &RunState,
        phases: &BTreeMap<String, Phase>,
        reading: &HostReading,
        now_ms: u64,
    ) -> BTreeMap<String, shprd_core::tick::FileOverlap> {
        let mut found = BTreeMap::new();
        let Some(run) = state.run.as_ref() else {
            return found;
        };
        let threshold = shprd_core::settings::Loaded::read(&self.home, Some(&self.repo))
            .map(|loaded| loaded.resolve(None).tasks().overlap_files)
            .unwrap_or(shprd_core::settings::DEFAULT_OVERLAP_FILES)
            as usize;
        if threshold == 0 {
            return found;
        }
        let waiting: Vec<&Task> = state
            .tasks
            .values()
            .map(|task| &**task)
            .filter(|task| {
                task.status == TaskStatus::Queued
                    && !task.held
                    && matches!(
                        phases.get(&task.id),
                        None | Some(Phase::ToDo | Phase::Queued)
                    )
                    && task.deps.iter().all(|dep| {
                        state
                            .tasks
                            .get(dep)
                            .is_some_and(|found| found.status == TaskStatus::Integrated)
                    })
            })
            .collect();
        if waiting.is_empty() {
            return found;
        }
        // What each running task has changed on its branch so far.
        let mut running: Vec<(&Task, Vec<String>)> = Vec::new();
        for task in state.tasks.values().map(|task| &**task) {
            let Some(attempt) = task.latest_attempt() else {
                continue;
            };
            let at_work = matches!(
                phases.get(&task.id),
                Some(Phase::Working | Phase::NeedsYou | Phase::Ready | Phase::Merging)
            );
            let stalled = reading
                .idle
                .get(&task.id)
                .is_some_and(|since| now_ms.saturating_sub(*since) >= shprd_views::news::QUIET_MS);
            if !at_work
                || stalled
                || matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped)
                || (attempt.stopped && attempt.report.is_none())
            {
                continue;
            }
            let changed = shprd_git::changed::task_changes(
                &self.repo,
                &run.integration_branch,
                &attempt.branch,
            )
            .unwrap_or_default();
            running.push((task, changed));
        }
        for task in waiting {
            let likely =
                shprd_core::overlap::likely_files(&task.title, &task.scope, &task.acceptance);
            if likely.is_empty() {
                continue;
            }
            let best = running
                .iter()
                .filter(|(other, _)| other.id != task.id)
                .map(|(other, changed)| {
                    (other, shprd_core::overlap::shared_files(&likely, changed))
                })
                .filter(|(_, files)| files.len() >= threshold)
                .max_by_key(|(_, files)| files.len());
            if let Some((other, files)) = best {
                self.tell_file_overlap(state, &task.id, &other.id, &files);
                found.insert(
                    task.id.clone(),
                    shprd_core::tick::FileOverlap {
                        on: other.id.clone(),
                        files,
                    },
                );
            }
        }
        found
    }

    /// Tells the coordinator, once per pair for this process, that a queued task
    /// waits for a running one because they share files.
    fn tell_file_overlap(&self, state: &RunState, task: &str, on: &str, files: &[String]) {
        static TOLD: std::sync::OnceLock<std::sync::Mutex<BTreeSet<String>>> =
            std::sync::OnceLock::new();
        let told = TOLD.get_or_init(Default::default);
        let first = told
            .lock()
            .map(|mut set| set.insert(format!("{}:{task}:{on}", self.repo.display())))
            .unwrap_or(false);
        if first {
            self.tell_coordinator(state, &shprd_core::overlap::hold_line(task, on, files));
        }
    }

    /// The tasks ready to land whose real diff touches a protected path they did
    /// not declare: they wait for the person's Accept whatever the merge policy.
    ///
    /// Only a task the planner could land is read, so a pass runs git for the
    /// few tasks at the gate and not for the whole plan. A task git cannot read
    /// here is not flagged; its landing reads the same branch and fails loudly.
    fn protected_tasks(&self, state: &RunState) -> BTreeSet<String> {
        state
            .tasks
            .values()
            .filter(|task| {
                !matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped)
                    && shprd_core::rules::ready_to_land(task).is_ok()
            })
            .filter(|task| {
                !shprd_git::changed::protected_hold_for_task(
                    &self.repo,
                    Some(&self.home),
                    state,
                    task,
                )
                .is_empty()
            })
            .map(|task| task.id.clone())
            .collect()
    }

    /// The programs a cut worker is handed to, in order: the worker role's program
    /// lines, then the configured workers.
    ///
    /// The role's list is what the brief's Settings block prints, so the ladder
    /// and the block agree. A settings file that cannot be read (or a role that
    /// names nobody) leaves the configured workers, which is the order a run had
    /// before the role settings existed. A `program/model` entry counts as its
    /// program, because a backup is chosen by program.
    fn worker_fallbacks(&self) -> (Vec<String>, usize) {
        let mut programs: Vec<String> =
            match shprd_core::settings::Loaded::read(&self.home, Some(&self.repo)) {
                Ok(loaded) => loaded
                    .resolve(None)
                    .role("worker")
                    .map(|role| {
                        // The worker's program lines, in order: the ladder
                        // moves a cut task to the next one. The first line is
                        // listed too, so a task on a later line can wrap round.
                        role.lines().iter().map(|line| line.agent_ref()).collect()
                    })
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            };
        let lines = programs.len();
        for worker in &self.config.roster.workers {
            let program = worker.split('/').next().unwrap_or(worker).trim();
            if !program.is_empty()
                && !programs
                    .iter()
                    .any(|kept| kept.split('/').next() == Some(program))
            {
                programs.push(program.to_owned());
            }
        }
        (programs, lines)
    }

    /// Tells the coordinator what changed, when a news desk is wired.
    ///
    /// The state is folded again so the pass's own writes are news on this pass.
    /// A fold that fails here is logged and not raised: the advance steps have
    /// already been recorded, and the next pass reads the log it can.
    fn news_pass(
        &self,
        retries: &BTreeMap<String, derived::ProviderCut>,
        reading: Option<&HostReading>,
    ) -> Vec<NewsSent> {
        let Some(desk) = &self.news else {
            return Vec::new();
        };
        let (state, events) = match ledger::load(&self.repo) {
            Ok(loaded) => loaded,
            Err(err) => {
                tracing::warn!(%err, "the news pass could not read the run");
                return Vec::new();
            }
        };
        let now_ms = desk.clock.now_ms();
        // The pass's own reading of the host serves the news too, so a pass asks
        // the host once. A host that could not be asked is no word at all: the
        // news is skipped rather than reading every worker as gone.
        let Some(reading) = reading else {
            tracing::warn!("the news pass skipped: the host could not be asked");
            return Vec::new();
        };
        let live = reading.live.clone();
        let rows = self.rows(
            &state,
            reading,
            retries,
            Some(&news::started_at(&events)),
            now_ms,
        );
        let snapshot = news::readings(
            &state,
            &self.repo,
            &rows,
            &events,
            &live,
            &reading.written,
            now_ms,
        );
        // The settle window is read afresh, so a change saved in the settings is
        // the next pass's window and not the next service start's.
        let desk = NewsDesk {
            coordinator: std::sync::Arc::clone(&desk.coordinator),
            settle_ms: settle_override_ms(&self.home, &self.repo).unwrap_or(desk.settle_ms),
            clock: std::sync::Arc::clone(&desk.clock),
        };
        news::tell(&desk, &self.repo, &state, &snapshot)
    }

    /// Reads the ladder's facts and plans its actions.
    ///
    /// The list is the worker role's program lines (`roles.worker.agents`, with
    /// the old `fallback` read as lines too), which the brief's Settings block prints, then the configured
    /// workers, so a setting nobody made keeps the roster's order.
    fn ladder_plan(&self, state: &RunState) -> LadderPass {
        let Some(source) = &self.fallback else {
            return LadderPass::default();
        };
        let agents = source.agents(state);
        // Nothing was cut off, so the ladder has nothing to do. The sign-in
        // probe behind `installed`/`signed_in` launches every CLI, so it is
        // only paid for when a backup could actually be chosen.
        // A cut older than the stale window is left to the person by the
        // ladder (unless it was already nudged), so it does not turn the
        // probes on either (MA16).
        let now = SystemClock.now_ms();
        let known = ladder_state(state);
        if !agents.iter().any(|agent| {
            agent.cut.as_ref().is_some_and(|cut| {
                now.saturating_sub(cut.at_ms) <= fallback::STALE_CUT_MS
                    || known
                        .tasks
                        .get(&agent.task)
                        .and_then(|task| task.agents.get(&agent.agent))
                        .is_some_and(|seen| seen.nudged.contains(&cut.id))
            })
        }) {
            return LadderPass::default();
        }
        let (worker_list, worker_lines) = self.worker_fallbacks();
        let sign_ins = source.sign_ins(&worker_list);
        let config = LadderConfig {
            waits_ms: Vec::new(),
            fallbacks: BTreeMap::from([(String::from("worker"), worker_list.clone())]),
            lines: BTreeMap::from([(String::from("worker"), worker_lines)]),
            installed: source.installed(),
            signed_in: sign_ins.signed_in,
            unverified: sign_ins.unverified,
            signed_out: sign_ins.signed_out,
        };
        let mut actions =
            fallback::plan(&ladder_state(state), &agents, SystemClock.now_ms(), &config);
        // The coordinator is planned with the rest, and answered apart: its
        // nudge is remembered here (it is no task with a ledger entry), and a
        // cut from before this pass's window is old news, not a card.
        actions.retain(|action| {
            if action.task() != fallback::COORDINATOR_TASK {
                return true;
            }
            match action {
                LadderAction::Nudge { cut, .. } => !coordinator_nudged(&self.repo, cut),
                LadderAction::GiveUp { reason, .. } => !fallback::is_stale_give_up(reason),
                LadderAction::Backup { .. } => false,
            }
        });
        let waits = config.waits().to_vec();
        let mut retries = BTreeMap::new();
        for agent in &agents {
            // A reviewer is never retried, so its cut is not the task's status;
            // and the coordinator is no task of the run.
            if matches!(agent.role, Role::Reviewer | Role::Coordinator) {
                continue;
            }
            let Some(cut) = &agent.cut else {
                continue;
            };
            let reading = fallback::retry(cut, &waits);
            retries.insert(
                agent.task.clone(),
                derived::ProviderCut {
                    // The live overlay `phases` builds names each task by its
                    // id, so that is the address the status rule compares.
                    agent: agent.task.clone(),
                    reason: reading.reason,
                    over: reading.over,
                    due_ms: reading.due_ms,
                },
            );
        }
        LadderPass { actions, retries }
    }

    /// The forge's word on every task with a branch, by task id.
    ///
    /// A local landing has no forge to ask, so there is no pull request fact to
    /// have; the planner reads the hand-in's checks instead.
    ///
    /// `tips` is this pass's branch-tip reading: the commit a landing would
    /// push, which is what the wait for a checks verdict is timed at. The
    /// forge's head is not: a pull request left at an older commit is replaced
    /// by the push, so its clock says nothing about the work that would land
    /// (the planner lands that case rather than waiting).
    fn state_prs(
        &self,
        state: &RunState,
        tips: &BTreeMap<String, String>,
    ) -> BTreeMap<String, PrFacts> {
        if self.local {
            return BTreeMap::new();
        }
        collect_pr_facts(self.facts.as_ref(), state, wants_forge_facts, tips)
    }

    /// Every task's phase, from the fold, the live overlay and the provider cut
    /// waiting to be retried.
    fn phases(
        &self,
        state: &RunState,
        _facts: &Facts,
        reading: &HostReading,
        retries: &BTreeMap<String, derived::ProviderCut>,
    ) -> BTreeMap<String, Phase> {
        let now_ms = SystemClock.now_ms();
        self.rows(state, reading, retries, None, now_ms)
            .into_iter()
            .map(|(id, (row, _))| (id, phase_of(row.status)))
            .collect()
    }

    /// Every task's derived status, from the fold, the live overlay and the
    /// provider cut waiting to be retried, with the signal each was derived
    /// from.
    ///
    /// The overlay is built from the live set: a task whose agent is running is
    /// reported at work, which is what keeps the planner from landing a commit
    /// an agent is still writing. A provider cut keeps the task Working while
    /// the ladder waits, and reads Needs you once the tries run out
    /// (`agents.py:127-131`).
    ///
    /// The derived status and its signal are returned together because the news
    /// needs both: the row a person sees, and the facts behind it (why an
    /// attempt failed, which reviews it had).
    ///
    /// `started` is when each task's newest attempt was spawned, when the caller
    /// has the log at hand: the status rules then hold a just-started task as
    /// at work for a moment, even before the host reports its agent. A caller
    /// without the log passes `None` and gets the rules without that grace.
    fn rows(
        &self,
        state: &RunState,
        reading: &HostReading,
        retries: &BTreeMap<String, derived::ProviderCut>,
        started: Option<&BTreeMap<String, u64>>,
        now_ms: u64,
    ) -> BTreeMap<String, (Derived, TaskSignal)> {
        let (live, idle, odd) = (&reading.live, &reading.idle, &reading.odd);
        let written = &reading.written;
        let index = shprd_views::cards::EscalationIndex::new(state);
        let (config, _) = self.pass_config();
        state
            .tasks
            .keys()
            .map(|id| {
                let mut signal = TaskSignal::from_state_indexed(
                    state,
                    &index,
                    id,
                    shprd_views::cards::wall_ms(),
                )
                .unwrap_or_default();
                signal.provider_cut = retries.get(id).cloned();
                signal.going_back = state.tasks.get(id).is_some_and(|task| {
                    shprd_core::tick::going_back(
                        state,
                        task,
                        config.review.rounds,
                        config.review.must_fix,
                    )
                });
                signal.started_ms = started.and_then(|at| at.get(id).copied());
                let agents = if live.contains(id) {
                    // An agent seen idle is quiet since it was first seen so: the
                    // status rules give it their grace and then read the task as
                    // waiting for a person, which frees its slot.
                    let mut quiet = idle.get(id).copied();
                    // An unreported worker whose record has been still is quiet
                    // since its last write, not since it was first seen.
                    if matches!(odd.get(id), Some(None))
                        && let Some(since) = unreported_quiet(written.get(id).copied(), now_ms)
                    {
                        quiet = Some(since);
                    }
                    LiveAgents::new(vec![LiveAgent {
                        address: id.clone(),
                        // The host's state goes through unchanged: a blocked
                        // agent reads "Needs you · asks" even with no hook ask.
                        activity: overlay_activity(
                            odd.get(id),
                            quiet,
                            written.get(id).copied(),
                            now_ms,
                        ),
                        since_ms: quiet,
                        ..LiveAgent::default()
                    }])
                } else {
                    LiveAgents::default()
                };
                let row = derived::derive_status(&signal, &agents, now_ms);
                (id.clone(), (row, signal))
            })
            .collect()
    }

    /// Runs one ladder action, recording its event and publishing it.
    fn run_ladder(&self, state: &RunState, action: &LadderAction) -> StepReport {
        if action.task() == fallback::COORDINATOR_TASK {
            return self.run_coordinator_action(state, action);
        }
        let result = match action {
            LadderAction::Nudge {
                task,
                attempt,
                agent,
                text,
                cut,
                kind,
                reason,
                tries,
            } => self.nudge_ladder(task, *attempt, agent, text, cut, *kind, reason, *tries),
            LadderAction::Backup {
                task,
                attempt,
                from,
                from_model,
                to,
                cut,
                kind,
                reason,
                handover,
            } => self.start_backup(
                state,
                task,
                *attempt,
                (from, from_model.as_deref()),
                to,
                cut,
                *kind,
                reason,
                handover,
            ),
            LadderAction::GiveUp {
                task,
                attempt,
                agent,
                cut,
                kind,
                reason,
                tries,
            } => self.give_up(task, *attempt, agent, cut, *kind, reason, *tries),
        };
        match result {
            Ok(report) => report,
            Err(reason) => {
                tracing::warn!(action = action.name(), task = action.task(), %reason, "ladder action failed");
                StepReport::err(action.name(), action.task(), reason)
            }
        }
    }

    /// The ladder's answer to a cut on the coordinator's own record (NA16): a
    /// passing cut is nudged once when its wait is due, and a lasting one is a
    /// card on the board, once. The coordinator is never replaced.
    fn run_coordinator_action(&self, state: &RunState, action: &LadderAction) -> StepReport {
        let task = fallback::COORDINATOR_TASK;
        let Some(source) = &self.fallback else {
            return StepReport::err(action.name(), task, "no fallback source is wired");
        };
        match action {
            LadderAction::Nudge {
                agent, text, cut, ..
            } => match source.nudge(task, agent, text) {
                Ok(detail) => {
                    remember_coordinator_nudge(&self.repo, cut);
                    StepReport::ok("nudge", task, detail, None)
                }
                Err(reason) => {
                    tracing::warn!(%reason, "the coordinator could not be nudged");
                    StepReport::err("nudge", task, reason)
                }
            },
            LadderAction::GiveUp { reason, .. } => {
                let body = format!("The coordinator can't answer: {reason}");
                if state
                    .escalations
                    .iter()
                    .any(|card| card.task.is_none() && card.body == body)
                {
                    return StepReport::ok("give_up", task, body, None);
                }
                let result = self.commit(EventKind::Escalated {
                    task: None,
                    body: body.clone(),
                    default_action: String::from(
                        "wait for the limit to lift, or move the coordinator to another program",
                    ),
                });
                match result {
                    Ok(seq) => {
                        self.notify(Some(seq));
                        StepReport::ok("give_up", task, body, Some(seq))
                    }
                    Err(reason) => StepReport::err("give_up", task, reason),
                }
            }
            LadderAction::Backup { .. } => {
                StepReport::err("backup", task, "the coordinator is never replaced")
            }
        }
    }

    /// Sends a carry-on message and records that it was sent.
    #[expect(clippy::too_many_arguments, reason = "one nudge's whole input")]
    fn nudge_ladder(
        &self,
        task: &str,
        attempt: u32,
        agent: &str,
        text: &str,
        cut: &str,
        kind: CutKind,
        reason: &str,
        tries: u32,
    ) -> Result<StepReport, String> {
        let source = self
            .fallback
            .as_ref()
            .ok_or_else(|| String::from("no fallback source is wired"))?;
        let detail = source.nudge(task, agent, text)?;
        let seq = self.commit(EventKind::Nudged {
            task: task.to_string(),
            attempt,
            agent: agent.to_string(),
            cut: cut.to_string(),
            class: provider_class(kind),
            reason: reason.to_string(),
            tries,
        })?;
        self.notify(Some(seq));
        Ok(StepReport::ok("nudge", task, detail, Some(seq)))
    }

    /// Starts the backup handover and records it, once per line.
    #[expect(clippy::too_many_arguments, reason = "one handover's whole input")]
    fn start_backup(
        &self,
        state: &RunState,
        task: &str,
        attempt: u32,
        (from, from_model): (&str, Option<&str>),
        to: &str,
        cut: &str,
        kind: CutKind,
        reason: &str,
        handover: &fallback::Handover,
    ) -> Result<StepReport, String> {
        let source = self
            .fallback
            .as_ref()
            .ok_or_else(|| String::from("no fallback source is wired"))?;
        let attempt_record = state
            .tasks
            .get(task)
            .and_then(|task| task.latest_attempt())
            .ok_or_else(|| format!("task {task:?} has no attempt to continue"))?;
        // A planned backup with no handover in its facts builds it now, once.
        let built;
        let handover = if *handover == fallback::Handover::default() {
            built = source.handover(state, task);
            &built
        } else {
            handover
        };
        let brief = fallback::handover_brief(task, from, to, reason, handover);
        let started = source.backup(task, attempt, from, to, &brief);
        let (started, detail) = match started {
            Ok(detail) => (true, detail),
            Err(err) => (false, err),
        };
        let seq = self.commit(EventKind::Backup {
            task: task.to_string(),
            attempt,
            from_agent: from.to_string(),
            from_model: from_model.map(str::to_string),
            to_agent: fallback::program_of(to).to_string(),
            to_model: fallback::model_of(to).map(str::to_string),
            cut: cut.to_string(),
            class: provider_class(kind),
            reason: reason.to_string(),
            worktree: attempt_record.worktree.clone(),
            branch: attempt_record.branch.clone(),
            started,
        })?;
        self.notify(Some(seq));
        if started {
            return Ok(StepReport::ok("backup", task, detail, Some(seq)));
        }
        // A failed handover is that line's one try: the person is told why, and
        // the next pass moves on to the next untried line (if there is one).
        let body = format!("{task}: {to} didn't start: {detail}");
        self.commit(EventKind::Escalated {
            task: Some(task.to_string()),
            body: body.clone(),
            default_action: String::from("pick the task up by hand"),
        })?;
        Err(body)
    }

    /// Records that the ladder ended and a person is needed.
    #[expect(clippy::too_many_arguments, reason = "one give-up's whole input")]
    fn give_up(
        &self,
        task: &str,
        attempt: u32,
        agent: &str,
        cut: &str,
        kind: CutKind,
        reason: &str,
        tries: u32,
    ) -> Result<StepReport, String> {
        let seq = self.commit(EventKind::ProviderGaveUp {
            task: task.to_string(),
            attempt,
            agent: agent.to_string(),
            cut: cut.to_string(),
            class: provider_class(kind),
            reason: reason.to_string(),
            tries,
        })?;
        self.notify(Some(seq));
        let body = format!("{task}: {reason}");
        let escalated = self.commit(EventKind::Escalated {
            task: Some(task.to_string()),
            body: body.clone(),
            default_action: String::from("pick the task up by hand"),
        })?;
        self.notify(Some(escalated));
        Ok(StepReport::ok("give_up", task, body, Some(seq)))
    }

    /// Runs one step, mapping a failure to a reported one.
    fn run_step(
        &self,
        config: &Config,
        state: &RunState,
        step: &Step,
        quiet: &BTreeSet<(String, String)>,
    ) -> StepReport {
        let mut cause: Option<String> = None;
        // The person may pause between the plan and this step: the log is read
        // again, so a pause recorded meanwhile still holds the step back.
        if matches!(
            step,
            Step::Start { .. } | Step::SendBack { .. } | Step::Land { .. }
        ) && self.paused_now(state)
        {
            return StepReport::done(step, "held: the run is paused", None);
        }
        let result = match step {
            Step::Start { .. } | Step::SendBack { .. } if self.disk_held().is_some() => {
                // Held, not failed: the task stays queued and the next pass asks again.
                return StepReport::done(
                    step,
                    "held: the disk is below its free-space floor",
                    None,
                );
            }
            Step::Start { task } => self.start_task(task),
            Step::Review { task } => self.review_task(state, task),
            Step::SkipReview { task } => self.skip_review(config, state, task),
            Step::Verdict { task } => self.verdict_task(config, state, task),
            Step::Land { task, policy } => match self.land_task(state, task, *policy) {
                Ok(report) => Ok(report),
                Err(fail) => {
                    // A person reads one plain sentence; the command line, the
                    // exit code and stderr go to the log and the pass's record.
                    tracing::warn!(task = %task, cause = %fail.cause, "a landing failed");
                    let line = fail.line.unwrap_or_else(|| {
                        format!(
                            "Couldn't merge {task}: it hit a problem on this machine while landing, and the details are in the shprd log"
                        )
                    });
                    cause = Some(fail.cause);
                    Err(line)
                }
            },
            Step::MarkLanded {
                task,
                outcome,
                head,
                number,
            } => self.mark_landed(state, task, *outcome, head.as_deref(), *number),
            Step::NeedsYou { task, body } => self.needs_you(task, body),
            Step::DepDropped { task, dep, body } => self.dep_dropped_card(step, task, dep, body),
            Step::ChecksStuck { task, ask, body } => self.checks_stuck_card(step, task, ask, body),
            Step::ChecksStuckClose { task, ask } => self.checks_stuck_close(step, task, ask),
            Step::RerunChecks {
                task,
                number,
                head,
                checks,
                attempt,
            } => self.rerun_checks(step, task, *number, head, checks, *attempt),
            Step::SendBack { task, attempt } => self.send_back(state, task, *attempt),
            Step::Escalate {
                task,
                body,
                ask,
                default_action,
            } => self.escalate_review(state, task, body, ask, default_action),
        };
        match result {
            Ok(report) => {
                self.clear_waiting(state, step.task());
                report
            }
            Err(reason) => {
                self.note_waiting(state, step.task(), &reason);
                // Logged, not raised: a failing step is news about one task, and
                // the pass must reach the others. A failure a person has already
                // been given a card for is logged quietly: the card is the
                // telling, and a line every pass is noise on top of it.
                let key = (step.task().to_string(), step.action().to_string());
                if quiet.contains(&key) {
                    tracing::debug!(action = step.action(), task = step.task(), %reason, "tick step still failing, already in front of a person");
                } else {
                    tracing::warn!(action = step.action(), task = step.task(), %reason, "tick step failed");
                }
                StepReport::failed(step, reason).with_cause(cause)
            }
        }
    }

    /// Clears the "Waiting: <path> is in use by <task>" line a queued task kept
    /// from when declared paths were a lock.
    ///
    /// Nothing waits on a path any more, but a task held at the running cap gets
    /// no step, so its old line would otherwise stay on its card. Once cleared
    /// the line reads "No longer waiting", so this writes nothing on later passes.
    fn clear_scope_waits(&self, state: &RunState) {
        for (id, task) in &state.tasks {
            let stale = task.status == TaskStatus::Queued
                && task.last_status.as_ref().is_some_and(|status| {
                    status.message.starts_with(WAITING_PREFIX)
                        && status.message.contains(" is in use by ")
                });
            if stale {
                self.clear_waiting(state, id);
            }
        }
    }

    /// Puts why a step is stuck on the task's card, once.
    ///
    /// The status line reads "Waiting: <reason>"; an identical line already on
    /// the card is not written again, so a step that fails every pass says it
    /// once. Best effort: a failed write is not worth failing the pass for.
    fn note_waiting(&self, state: &RunState, task: &str, reason: &str) {
        let message = waiting_message(reason);
        let current = state
            .tasks
            .get(task)
            .and_then(|found| found.last_status.as_ref())
            .map(|status| status.message.as_str());
        if current == Some(message.as_str()) {
            return;
        }
        let progress = state
            .tasks
            .get(task)
            .and_then(|found| found.last_status.as_ref())
            .and_then(|status| status.progress);
        let _ = self.commit(EventKind::TaskStatus {
            task: task.to_string(),
            message,
            progress,
        });
    }

    /// Clears a "Waiting:" line once a step for the task has succeeded.
    fn clear_waiting(&self, state: &RunState, task: &str) {
        let Some(status) = state
            .tasks
            .get(task)
            .and_then(|found| found.last_status.as_ref())
        else {
            return;
        };
        if !status.message.starts_with(WAITING_PREFIX) {
            return;
        }
        let _ = self.commit(EventKind::TaskStatus {
            task: task.to_string(),
            message: String::from("No longer waiting"),
            progress: status.progress,
        });
    }

    /// Starts an agent on a queued task through the caller's spawn path.
    fn start_task(&self, task: &str) -> Result<StepReport, String> {
        self.spawn_attempt(
            &Step::Start {
                task: task.to_string(),
            },
            task,
        )
    }

    /// Sends a task whose review failed back for another attempt.
    ///
    /// The attempt is started by the caller's spawn path, which is the one
    /// `shprd agent spawn --task` and a start use: the failed attempt is
    /// archived, and the new brief carries "why the previous attempt was sent
    /// back" from the review gate the log holds, so nothing about spawning or
    /// about the findings is written a second time here.
    ///
    /// A send-back that does not start is escalated once, in the task's name:
    /// the planner stops planning the same failure, so without the card the
    /// task would sit at `Failed` for ever with nothing in the ledger saying
    /// why. The card names the one verb that recovers it.
    fn send_back(&self, state: &RunState, task: &str, attempt: u32) -> Result<StepReport, String> {
        let step = Step::SendBack {
            task: task.to_string(),
            attempt,
        };
        // A landing clash goes to the worker that still has the work open before
        // a new attempt is spent on it; the detail of whichever path was taken
        // is what the pass reports.
        let mut taken = None;
        if let Some(fixer) = self.fix_clash.as_ref()
            && let Some(found) = state.tasks.get(task)
            && shprd_core::rules::clash_fix_in_session(found)
        {
            match self.fix_clash_in_session(state, fixer, task) {
                Ok(detail) => {
                    return Ok(StepReport::done(&step, detail, self.last_seq()));
                }
                Err(why) => {
                    // The log says which path was taken: the fresh attempt that
                    // follows is told apart from an ordinary send-back by this.
                    if let Some(attempt) = found.latest_attempt() {
                        let _ = self.commit(EventKind::ClashFixUnreached {
                            task: task.to_string(),
                            attempt: attempt.n,
                            reason: why.clone(),
                        });
                    }
                    taken = Some(format!(
                        "{task}: no session to fix the clash in ({why}); starting a fresh attempt"
                    ));
                }
            }
        }
        match (self.start)(&self.repo, task) {
            Ok(detail) => self.report_spawn(
                &step,
                match taken {
                    Some(note) => format!("{note}: {detail}"),
                    None => detail,
                },
            ),
            Err(reason) => {
                let told = self.escalate_send_back_failure(state, task, attempt, &reason);
                match told {
                    Ok(()) => Err(reason),
                    Err(escalation) => Err(format!(
                        "{reason}; the escalation could not be recorded either: {escalation}"
                    )),
                }
            }
        }
    }

    /// Sends a clash to the attempt's own worker and records that it went.
    ///
    /// The message names the files in conflict and the commits that landed in
    /// between, and asks for the base to be merged with only the conflicts
    /// resolved. The record is made after the message went (nothing is undone if
    /// the worker cannot be reached), but the rules are asked first, so a clash
    /// the log would refuse is never sent. `Err` says why no session could be
    /// reached, and the caller falls back to a fresh attempt.
    fn fix_clash_in_session(
        &self,
        state: &RunState,
        fixer: &ClashFixer,
        task: &str,
    ) -> Result<String, String> {
        let found = state
            .tasks
            .get(task)
            .ok_or_else(|| format!("no task {task:?} in this run"))?;
        let attempt = found
            .latest_attempt()
            .ok_or_else(|| format!("task {task:?} has no attempt"))?;
        let run = state.run.as_ref().ok_or("the run has not started")?;
        let base = if self.local {
            run.review_base(true).to_string()
        } else {
            shprd_git::changed::landing_target(
                self.forge(),
                &attempt.branch,
                run.review_base(false),
            )
        };
        let brief = shprd_git::land::clash_brief(&self.repo, &base, &attempt.branch);
        let kind = EventKind::ClashFixSent {
            task: task.to_string(),
            attempt: attempt.n,
            files: brief.files.clone(),
            how: String::new(),
        };
        state
            .check_as(
                &self.actor,
                &kind,
                shprd_core::log::Clock::now_ms(&shprd_core::log::SystemClock),
            )
            .map_err(|err| err.to_string())?;
        let message = clash_message(task, attempt.n, &brief);
        let how = fixer(&self.repo, task, &message)?;
        let seq = self.commit(EventKind::ClashFixSent {
            task: task.to_string(),
            attempt: attempt.n,
            files: brief.files,
            how: how.clone(),
        })?;
        self.notify(Some(seq));
        Ok(format!(
            "{task}: clashed with {base}; sent to its own worker ({how}), no new attempt"
        ))
    }

    /// Raises the card of a task whose review stalled (the same finding came
    /// back, or the rounds are spent), once, for the coordinator to settle.
    ///
    /// The verdict decision normally records this card as it decides the round;
    /// the planner plans this step for a failure that reached the log any other
    /// way, so the card exists under the service's tick alone, with nothing
    /// typed into a terminal. The body says why it stalled, what failed, and
    /// names the verb behind each choice.
    fn escalate_review(
        &self,
        state: &RunState,
        task: &str,
        body: &str,
        ask: &str,
        default_action: &str,
    ) -> Result<StepReport, String> {
        let step = Step::Escalate {
            task: task.to_string(),
            body: body.to_string(),
            ask: ask.to_string(),
            default_action: default_action.to_string(),
        };
        let found = state
            .tasks
            .get(task)
            .ok_or_else(|| format!("no task {task:?} in this run"))?;
        let attempt = found
            .latest_attempt()
            .ok_or_else(|| format!("task {task:?} has no attempt to decide"))?
            .n;
        let mut last = None;
        // One card per failure: the marker names the attempt and its failed
        // rounds, and the verdict decision writes the same one, so the two
        // never make two cards.
        let landing = ask.contains("-landing-");
        let marker = if landing {
            shprd_core::gate::landing_spent_prefix(
                task,
                attempt,
                shprd_core::gate::failed_landing_rounds(found),
            )
        } else {
            shprd_core::gate::rounds_spent_prefix(
                task,
                attempt,
                shprd_core::gate::failed_review_rounds(found),
            )
        };
        let told = state.escalations.iter().any(|escalation| {
            escalation.task.as_deref() == Some(task) && escalation.body.starts_with(&marker)
        });
        if !told {
            let seq = self.commit(EventKind::Escalated {
                task: Some(task.to_string()),
                body: body.to_string(),
                default_action: default_action.to_string(),
            })?;
            self.notify(Some(seq));
            last = Some(seq);
        }
        // The choices are a card the person answers through the API, which is
        // what makes the escalation something a board can act on rather than
        // read. It is raised once, by the id that names the attempt.
        if !state
            .asks
            .contains_key(&(task.to_string(), ask.to_string()))
        {
            let seq = self.raise_rounds_card(found, ask, body)?;
            if seq.is_some() {
                last = seq;
            }
        }
        Ok(StepReport::done(&step, body.to_string(), last))
    }

    /// Raises the card of a task whose dependency was dropped, once.
    ///
    /// Its id names the dependency, so a second pass finds the ask in the log
    /// and plans nothing; `start anyway` is read by the spawn rule.
    fn dep_dropped_card(
        &self,
        step: &Step,
        task: &str,
        dep: &str,
        body: &str,
    ) -> Result<StepReport, String> {
        let options: Vec<String> = shprd_core::gate::DEP_DROPPED_OPTIONS
            .iter()
            .map(|choice| (*choice).to_string())
            .collect();
        let id = shprd_core::gate::dep_dropped_ask(dep);
        let seq = self.raise_card(task, &id, body, options)?;
        if let Some(seq) = seq {
            self.notify(Some(seq));
        }
        Ok(StepReport::done(step, body.to_string(), seq))
    }

    /// Raises the card of a pull request whose checks never settle, once.
    ///
    /// Its id names the head and a number, so a second pass finds the ask in the
    /// log and plans nothing; the answer is read by the land step
    /// (`land anyway`) and the follow-up (`drop it`).
    fn checks_stuck_card(
        &self,
        step: &Step,
        task: &str,
        ask: &str,
        body: &str,
    ) -> Result<StepReport, String> {
        let options: Vec<String> = shprd_core::gate::CHECKS_STUCK_OPTIONS
            .iter()
            .map(|choice| (*choice).to_string())
            .collect();
        let seq = self.raise_card(task, ask, body, options)?;
        if let Some(seq) = seq {
            self.notify(Some(seq));
        }
        Ok(StepReport::done(step, body.to_string(), seq))
    }

    /// Reruns a pull request's cancelled checks (a job no runner picked up) and
    /// records it in the log, so no card is raised for a runner shortage.
    fn rerun_checks(
        &self,
        step: &Step,
        task: &str,
        number: u64,
        head: &str,
        checks: &[String],
        attempt: u32,
    ) -> Result<StepReport, String> {
        let names = checks.join(", ");
        // Counted even when the forge fails or reran nothing, so a forge that
        // cannot rerun still ends in the card instead of a loop.
        self.facts.note_checks_rerun(task, head);
        let reran = self.forge().rerun_cancelled(number).map_err(|err| {
            format!("{task}: could not rerun the cancelled checks ({names}): {err}")
        })?;
        let line = if reran.is_empty() {
            format!(
                "{task}: checks {names} were cancelled and the forge reran none (rerun {attempt} of {})",
                shprd_core::gate::MAX_CHECKS_RERUNS
            )
        } else {
            format!(
                "{task}: reran cancelled checks {} (no runner picked them up; rerun {attempt} of {})",
                reran.join(", "),
                shprd_core::gate::MAX_CHECKS_RERUNS
            )
        };
        // A progress record in the run's log (it never moves the task's status),
        // so the rerun shows in the task's history, not only in a tracing line.
        let message: String = line
            .strip_prefix(&format!("{task}: "))
            .unwrap_or(&line)
            .chars()
            .take(shprd_core::event::TASK_STATUS_MAX_CHARS)
            .collect();
        let seq = self.commit(EventKind::TaskStatus {
            task: task.to_string(),
            message,
            progress: None,
        })?;
        self.notify(Some(seq));
        Ok(StepReport::done(step, line, Some(seq)))
    }

    /// Closes a stuck-checks card that says "no checks" now that checks exist.
    fn checks_stuck_close(&self, step: &Step, task: &str, ask: &str) -> Result<StepReport, String> {
        let seq = self.commit(EventKind::AskAnswered {
            task: task.to_string(),
            ask: ask.to_string(),
            answer: shprd_core::state::CLOSED_CHECKS_STARTED.to_string(),
        })?;
        self.notify(Some(seq));
        Ok(StepReport::done(
            step,
            format!("{task}: closed the card {ask}, its checks started"),
            Some(seq),
        ))
    }

    /// Writes the answerable card for a review that spent its rounds.
    ///
    /// Both halves are the ask machinery the CLI uses: the queue file, which is
    /// what `POST /api/asks/answer` claims, and the `AskRaised` event, which is
    /// what the fold, `/api/asks` and the derived status read. The card never
    /// expires, because the decision is the person's to make when they get to
    /// it, and its id names the failed attempt so one failure has one card.
    fn raise_rounds_card(&self, task: &Task, id: &str, text: &str) -> Result<Option<u64>, String> {
        self.raise_card(&task.id, id, text, shprd_core::gate::spent_options(task))
    }

    /// Writes an answerable card with `options`: the queue file and the event.
    fn raise_card(
        &self,
        task: &str,
        id: &str,
        text: &str,
        options: Vec<String>,
    ) -> Result<Option<u64>, String> {
        let now_ms = SystemClock.now_ms();
        let ask = shprd_core::ask::Ask::new(
            id.to_string(),
            task.to_string(),
            shprd_core::ask::AskKind::Question,
            text.to_string(),
            now_ms,
        )
        .with_options(options.clone());
        let queue = shprd_core::ask::AskQueue::for_repo(&self.repo);
        match queue.raise(&ask) {
            Ok(()) | Err(shprd_core::ask::AskError::AlreadyRaised { .. }) => {}
            Err(err) => return Err(format!("writing the card: {err}")),
        }
        let event = match ledger::commit(
            &self.repo,
            &self.actor,
            EventKind::AskRaised {
                task: task.to_string(),
                ask: id.to_string(),
                ask_kind: shprd_core::ask::AskKind::Question,
                text: text.to_string(),
                options,
                created_at_ms: now_ms,
                expires_at_ms: None,
            },
        ) {
            Ok(event) => Some(event.seq),
            // Another writer raised it first: the card is there, which is what
            // the step wanted.
            Err(ledger::CommitError::Refused(RuleError::AskAlreadyRaised { .. })) => None,
            Err(err) => return Err(format!("recording the card: {err}")),
        };
        after_write(&self.after_write, &self.repo);
        Ok(event)
    }

    /// Runs the caller's spawn path for one attempt and reports what it did.
    ///
    /// The spawn records the attempt and its resources itself, so the step's
    /// sequence is the log's newest line rather than one this executor wrote.
    fn report_spawn(&self, step: &Step, detail: String) -> Result<StepReport, String> {
        let seq = self.last_seq();
        self.notify(seq);
        after_write(&self.after_write, &self.repo);
        Ok(StepReport::done(step, detail, seq))
    }

    /// Starts the attempt `step` names through the caller's spawn path.
    fn spawn_attempt(&self, step: &Step, task: &str) -> Result<StepReport, String> {
        let detail = (self.start)(&self.repo, task)?;
        self.report_spawn(step, detail)
    }

    /// Records once that a send-back the pass planned did not start.
    ///
    /// The body begins with [`shprd_core::gate::send_back_failure_prefix`], which
    /// the planner compares, so the same failed attempt costs one spawn attempt
    /// and one card rather than one of each every pass.
    fn escalate_send_back_failure(
        &self,
        state: &RunState,
        task: &str,
        attempt: u32,
        reason: &str,
    ) -> Result<(), String> {
        let marker = shprd_core::gate::send_back_failure_prefix(task, attempt);
        let already = state.escalations.iter().any(|escalation| {
            escalation.task.as_deref() == Some(task) && escalation.body.starts_with(&marker)
        });
        if already {
            return Ok(());
        }
        let seq = self.commit(EventKind::Escalated {
            task: Some(task.to_string()),
            body: format!("{marker}{reason}"),
            default_action: format!(
                "fix what the card names, then run `shprd agent spawn --task {task}`: the engine \
                 plans no second send-back for this attempt"
            ),
        })?;
        self.notify(Some(seq));
        Ok(())
    }

    /// Starts the reviewer on a task that handed in, through the caller's
    /// review path.
    ///
    /// It is `shprd agent review` with the same arguments the verb uses, so the
    /// cross-vendor rule, the packet, the brief and the kickoff are one code
    /// path, and the request it records is what stops the next pass repeating
    /// the step.
    ///
    /// A review that does not start is escalated once, in the task's own name:
    /// the request may already be in the log, which stops the next pass planning
    /// the step again, so without the escalation the task would sit at Reported
    /// for ever with nothing in the ledger saying why. The escalation names the
    /// failure and the one verb that recovers it.
    fn review_task(&self, state: &RunState, task: &str) -> Result<StepReport, String> {
        if let Some(report) = self.clash_before_review(state, task)? {
            return Ok(report);
        }
        if let Some(report) = self.carry_decision_over(state, task)? {
            return Ok(report);
        }
        let review = self
            .review
            .as_ref()
            .ok_or_else(|| String::from("no reviewer is configured"))?;
        let detail = match review(&self.repo, task) {
            Ok(detail) => detail,
            Err(reason) => {
                let escalated = self.escalate_review_failure(state, task, &reason);
                return match escalated {
                    Ok(()) => Err(reason),
                    Err(escalation) => Err(format!(
                        "{reason}; the escalation could not be recorded either: {escalation}"
                    )),
                };
            }
        };
        let step = Step::Review {
            task: task.to_string(),
        };
        let seq = self.last_seq();
        self.notify(seq);
        after_write(&self.after_write, &self.repo);
        Ok(StepReport::done(&step, detail, seq))
    }

    /// Sends a hand-in back before its review when its branch would clash with
    /// the integration branch as it stands now.
    ///
    /// The clash is recorded exactly as a landing records one (a failed
    /// `integrate` gate and a ledger note), so the planner redoes the task at
    /// once without spending a review round, and the person never Accepts work
    /// that cannot land. `None` when the branch merges cleanly or git cannot
    /// tell, and the review goes ahead.
    fn clash_before_review(
        &self,
        state: &RunState,
        task: &str,
    ) -> Result<Option<StepReport>, String> {
        let (Some(run), Some(found)) = (state.run.as_ref(), state.tasks.get(task)) else {
            return Ok(None);
        };
        let Some(attempt) = found.latest_attempt() else {
            return Ok(None);
        };
        let Some((clashing, files)) =
            land::clash_before_review(&self.repo, &run.integration_branch, &attempt.branch)
        else {
            return Ok(None);
        };
        // The note names the commit when git can resolve it, else the branch.
        let head = Git::new(&self.repo)
            .rev_parse(&attempt.branch)
            .unwrap_or_else(|_| attempt.branch.clone());
        let err = LandError::Conflict {
            commit: head,
            files,
            pr: None,
        };
        // The finding names the ref the work clashed with, so the redo merges
        // the very tip it has to land on, not a stale local ref.
        let redone = self.redo_follows(state, found);
        let seq = self.record_conflict(found, &clashing, &err, redone)?;
        after_write(&self.after_write, &self.repo);
        let step = Step::Review {
            task: task.to_string(),
        };
        Ok(Some(StepReport::done(
            &step,
            conflict_message(task, &err),
            seq,
        )))
    }

    /// Carries a person's decision to a redo that only resolved a merge clash,
    /// so the redo is not reviewed from scratch.
    ///
    /// The earlier attempt was taken as it is by the person and then clashed
    /// with later work; this attempt redid it on top of the latest. When what
    /// the worker changed beyond merging the base and resolving the conflicts is
    /// nothing ([`shprd_git::changed::beyond_conflict_resolution`]; a file the worker had to resolve is a change, so it is reviewed), the person's
    /// decision stands for the redo and the engine records that, citing the
    /// answer, the accepted head and the redo's head. Any other change goes to a
    /// review of that change alone (the packet carries only the delta). `None`
    /// when there is no decision to carry, or git cannot tell.
    fn carry_decision_over(
        &self,
        state: &RunState,
        task: &str,
    ) -> Result<Option<StepReport>, String> {
        let (Some(run), Some(found)) = (state.run.as_ref(), state.tasks.get(task)) else {
            return Ok(None);
        };
        let (Some(decision), Some(attempt)) = (
            shprd_core::rules::carried_decision(found),
            found.latest_attempt(),
        ) else {
            return Ok(None);
        };
        // The tip is the task's own branch ref, never a bare name a tag or a
        // remote branch could shadow.
        let Ok(head) =
            Git::new(&self.repo).rev_parse(&format!("refs/heads/{}^{{commit}}", attempt.branch))
        else {
            return Ok(None);
        };
        // A redo that made no commit of its own is the accepted work again, and
        // it clashed again: nothing was done about the clash, so nothing carries.
        if head == decision.head {
            return Ok(None);
        }
        // The same base the review packet's delta reads: the branch the task
        // lands into.
        let base = if self.local {
            run.review_base(true).to_string()
        } else {
            shprd_git::changed::landing_target(
                self.forge(),
                &attempt.branch,
                run.review_base(false),
            )
        };
        let delta = shprd_git::changed::beyond_conflict_resolution(
            &self.repo,
            &base,
            &decision.head,
            &head,
        );
        if !matches!(&delta, Ok(Some(delta)) if delta.trim().is_empty()) {
            return Ok(None);
        }
        let seq = self.commit(EventKind::ReviewCarriedOver {
            task: task.to_string(),
            attempt: attempt.n,
            decision_seq: decision.seq,
            accepted_head: decision.head.clone(),
            head: head.clone(),
        })?;
        self.notify(Some(seq));
        let step = Step::Review {
            task: task.to_string(),
        };
        Ok(Some(StepReport::done(
            &step,
            format!(
                "{task}: redone only to resolve a clash; the person's answer (event {}) on {} carries over to {head}",
                decision.seq, decision.head
            ),
            Some(seq),
        )))
    }

    /// Passes a task on its own checks because review is off.
    ///
    /// Recorded as a `ReviewSkipped` event, so the log says the pass had no
    /// review behind it; the rules refuse it for anything but a clean hand-in
    /// that no review was requested for.
    fn skip_review(
        &self,
        config: &Config,
        state: &RunState,
        task: &str,
    ) -> Result<StepReport, String> {
        let step = Step::SkipReview {
            task: task.to_string(),
        };
        let attempt = state
            .tasks
            .get(task)
            .and_then(|found| found.latest_attempt())
            .ok_or_else(|| format!("task {task:?} has no attempt to pass"))?
            .n;
        // What turned review off is written on the event, so the log says why.
        let settings = if config.review.rounds == 0 {
            "tasks.review_rounds = 0".to_string()
        } else if self.review.is_none() {
            "no reviewer configured (no installed worker CLI for the reviewer role)".to_string()
        } else {
            "the reviewer role cannot review (settings: reviewer)".to_string()
        };
        let seq = self.commit(EventKind::ReviewSkipped {
            task: task.to_string(),
            attempt,
            settings: settings.clone(),
        })?;
        self.notify(Some(seq));
        Ok(StepReport::done(
            &step,
            format!("{task}: review is off, passed on its checks"),
            Some(seq),
        ))
    }

    /// Decides the review of a task whose reviewer has written its findings.
    ///
    /// The reviewer cannot record anything itself: it writes `findings.json` and
    /// stops. This is what turns that file into the gate result the run waits
    /// for, through the same [`shprd_core::gate::decide`] the `review-verdict`
    /// verb and the watchdog use, so the policy, the provenance and the events
    /// cannot drift between the three. The plan only offers a settled file, and
    /// the recorded gate result is what stops the next pass deciding it again.
    ///
    /// A file that is not a findings list is a reviewer's mistake, not a
    /// decision: it is escalated once, in the task's name, and left for a person.
    fn verdict_task(
        &self,
        config: &Config,
        state: &RunState,
        task: &str,
    ) -> Result<StepReport, String> {
        let step = Step::Verdict {
            task: task.to_string(),
        };
        let found = state
            .tasks
            .get(task)
            .ok_or_else(|| format!("no task {task:?} in this run"))?;
        let attempt = tick::awaiting_verdict(found)
            .ok_or_else(|| format!("task {task:?} has no review waiting on a verdict"))?;
        let run = state
            .run
            .as_ref()
            .ok_or_else(|| String::from("the run has not started"))?;
        let layout = Layout::from_settings(&self.home, &self.repo);
        let reviews = layout.reviews_root();
        let path = shprd_core::review::findings_path(&reviews, &run.run_id, task, attempt);
        // A file written before the review was requested is not its verdict.
        if shprd_core::review::settled_since(&path, review_requested_at(found)).is_none() {
            return Err(format!(
                "{}: no findings written since the review was requested",
                path.display()
            ));
        }
        let bytes =
            std::fs::read(&path).map_err(|err| format!("reading {}: {err}", path.display()))?;
        let findings = match shprd_core::review::parse_findings(&bytes, &path) {
            Ok(findings) => findings,
            Err(err) => {
                // The watchdog asks the reviewer to rewrite the file; this pass
                // cannot, so it waits out the same grace before it escalates.
                // The grace runs from when this service first saw the bad
                // file, not from its mtime: an old file would otherwise be
                // escalated before the watchdog ever asked.
                let age = bad_findings_age(&path);
                if age < shprd_core::review::REWRITE_GRACE {
                    return Ok(StepReport::done(
                        &step,
                        format!("{task}: waiting for the reviewer to rewrite its findings"),
                        None,
                    ));
                }
                let seq = self.escalate_invalid_findings(state, task, &err.to_string())?;
                return Ok(StepReport::done(
                    &step,
                    format!("{task}: the reviewer's findings could not be read: {err}"),
                    seq,
                ));
            }
        };
        let source = gate::provenance(found, attempt, &bytes).ok_or_else(|| {
            format!(
                "no review was requested for {task} attempt {attempt}: a verdict needs a reviewer"
            )
        })?;
        // A round a person granted by answering the card is one more round the
        // decision may use before it asks again.
        let policy = shprd_core::config::Review {
            rounds: gate::allowance(state, found, config.review.rounds),
            must_fix: config.review.must_fix,
        };
        let decided = gate::decide(found, attempt, findings, source, policy);
        // The verdict and its card are one decision, written all or none.
        let last = match self.commit_verdict(decided.events) {
            Ok(Some(seq)) => {
                self.notify(Some(seq));
                Some(seq)
            }
            // A `shprd watch`, or another process, decided this attempt's
            // review between this pass reading the log and appending the
            // verdict. The rules refuse a second verdict for one attempt, so
            // nothing is written; closing the tab is still right, and the run
            // is in the state this step wanted.
            Ok(None) => {
                if self.close_reviewer_task(task, attempt) {
                    self.clear_review_history(state, task, attempt);
                }
                return Ok(StepReport::done(
                    &step,
                    format!("{task}'s review was already decided"),
                    self.last_seq(),
                ));
            }
            Err(reason) => return Err(reason),
        };
        if self.close_reviewer_task(task, attempt) {
            self.clear_review_history(state, task, attempt);
        }
        let detail = if decided.passed {
            format!("{task}'s review passed")
        } else {
            format!(
                "{task}'s review failed: {} blocking finding(s)",
                decided.blocking
            )
        };
        Ok(StepReport::done(&step, detail, last))
    }

    /// Appends a verdict's events as one batch, folding "already decided" into
    /// `Ok(None)`; the answer is the last event's sequence.
    ///
    /// The log refuses a second review verdict for one attempt, and that refusal
    /// is news about the run rather than a failure of this pass: another decider
    /// got there first.
    fn commit_verdict(&self, kinds: Vec<EventKind>) -> Result<Option<u64>, String> {
        match ledger::commit_batch(&self.repo, &self.actor, kinds) {
            Ok(events) => {
                after_write(&self.after_write, &self.repo);
                Ok(events.last().map(|event| event.seq))
            }
            Err(ledger::CommitError::Refused(RuleError::ReviewAlreadyDecided { .. })) => Ok(None),
            Err(err) => Err(err.to_string()),
        }
    }

    /// Closes the reviewer's tab after a verdict, logging a host that refuses.
    ///
    /// A close that fails is never fatal: the gate result is already recorded,
    /// and failing the step would report the review as undecided.
    ///
    /// Returns whether the tab is closed (or there was nothing to close).
    fn close_reviewer_task(&self, task: &str, attempt: u32) -> bool {
        if let Some(close) = &self.close_reviewer
            && let Err(err) = close(&self.repo, task, attempt)
        {
            tracing::warn!(task, %err, "the reviewer's tab did not close after its verdict");
            return false;
        }
        true
    }

    /// The modification time of a task's findings file, in milliseconds.
    fn findings_mtime_ms(&self, state: &RunState, task: &str) -> Option<u128> {
        let run = state.run.as_ref()?;
        let attempt = tick::awaiting_verdict(state.tasks.get(task)?)?;
        let path = shprd_core::review::findings_path(
            &Layout::from_settings(&self.home, &self.repo).reviews_root(),
            &run.run_id,
            task,
            attempt,
        );
        let modified = std::fs::metadata(path).ok()?.modified().ok()?;
        Some(
            modified
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_millis(),
        )
    }

    /// Records once that a reviewer's findings file could not be read.
    ///
    /// The body begins with [`shprd_core::review::invalid_findings_prefix`], so a
    /// pass after the first finds the escalation and says nothing again. The
    /// planner reads the same marker, so the file is left for a person rather
    /// than decided over and over.
    fn escalate_invalid_findings(
        &self,
        state: &RunState,
        task: &str,
        reason: &str,
    ) -> Result<Option<u64>, String> {
        let marker = shprd_core::review::invalid_findings_prefix(task);
        // A file rewritten (and still unreadable) after the last escalation is a
        // new mistake, escalated again; the planner only offers it then.
        let already = state.tasks.get(task).is_some_and(|found| {
            shprd_core::tick::invalid_findings_escalated_at(state, found).is_some_and(|at| {
                let modified = self.findings_mtime_ms(state, task).unwrap_or(0);
                modified <= u128::from(at)
            })
        });
        if already {
            return Ok(None);
        }
        let seq = self.commit(EventKind::Escalated {
            task: Some(task.to_string()),
            body: format!("{marker}{reason}"),
            default_action: String::from(shprd_core::review::INVALID_FINDINGS_ACTION),
        })?;
        self.notify(Some(seq));
        Ok(Some(seq))
    }

    /// Records once that the engine's review of `task` did not start.
    ///
    /// The body begins with [`review_failure_prefix`], so a second failed pass
    /// finds the first escalation and says nothing again. The default action is
    /// the way forward for the state the failure left: a request may already be
    /// in the log (which stops the next pass planning the step, so only
    /// `--again` recovers it), or none is (so the engine retries on the next
    /// pass once the cause is fixed).
    fn escalate_review_failure(
        &self,
        state: &RunState,
        task: &str,
        reason: &str,
    ) -> Result<(), String> {
        // Every reviewer is out of quota: one plain card with the choices in
        // words, not an escalation naming commands.
        if let Some((_, why)) =
            reason.split_once(&format!("{}: ", shprd_core::review::NO_REVIEWER_LEFT))
        {
            let attempt = attempt_of(state, task);
            let prefix = format!("{}{attempt}-", shprd_core::review::STUCK_ASK_PREFIX);
            let open = state
                .asks
                .values()
                .any(|ask| ask.task == task && ask.id.starts_with(&prefix) && ask.answer.is_none());
            if open {
                return Ok(());
            }
            let n = state
                .asks
                .values()
                .filter(|ask| ask.task == task && ask.id.starts_with(&prefix))
                .count();
            let text = shprd_core::review::none_left_body(task, attempt, why);
            let id = shprd_core::review::stuck_ask(attempt, n + 1);
            return self
                .raise_card(task, &id, &text, shprd_core::review::stuck_options())
                .map(|_| ());
        }
        let marker = review_failure_prefix(task);
        let already = state.escalations.iter().any(|escalation| {
            escalation.task.as_deref() == Some(task) && escalation.body.starts_with(&marker)
        });
        if already {
            return Ok(());
        }
        let default_action = if self.review_requested(task) {
            format!(
                "fix what the escalation names, then run `shprd agent review --task {task} \
                 --again`: it closes the reviewer tab and starts a new review"
            )
        } else {
            format!(
                "fix what the escalation names; the engine retries the review on its next \
                 pass, or run `shprd agent review --task {task}` by hand"
            )
        };
        let seq = self.commit(EventKind::Escalated {
            task: Some(task.to_string()),
            body: format!("{marker}{reason}"),
            default_action,
        })?;
        self.notify(Some(seq));
        Ok(())
    }

    /// Whether the log, as the failed review left it, holds a request for the
    /// task's newest attempt.
    ///
    /// The state a pass was planned from is older than the failed review, so it
    /// cannot answer this: the review records its request before the step that
    /// fails. A log that cannot be read answers `false`, which only makes the
    /// escalation suggest a plain review.
    fn review_requested(&self, task: &str) -> bool {
        ledger::load(&self.repo)
            .ok()
            .and_then(|(latest, _)| {
                latest
                    .tasks
                    .get(task)
                    .and_then(|task| task.latest_attempt())
                    .map(|attempt| !attempt.reviews.is_empty())
            })
            .unwrap_or(false)
    }

    /// Lands a task through its own pull request, as `shprd land` does.
    ///
    /// The composition is the same one the verb uses: the rule is re-asked here
    /// (a pass may have been planned from a log that has since moved), the
    /// branch's head is read, an approval counts only for that exact commit, and
    /// every outcome is recorded once per head. The policy is the one the plan
    /// decided the landing under — the pass's own settings resolution asked about
    /// the branch the landing writes — so the report and the planner never
    /// disagree about who merged what.
    fn land_task(
        &self,
        state: &RunState,
        task: &str,
        policy: MergePolicy,
    ) -> Result<StepReport, LandFail> {
        let repo_name = self
            .repo
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| {
                format!(
                    "cannot name the repository: {} has no last path component",
                    self.repo.display()
                )
            })?;
        // One land of a task at a time across processes: a hand-run `shprd tick`
        // or `shprd land` waits here, then finds the task landed.
        let layout = Layout::from_settings(&self.home, &self.repo);
        // `try_`: another lander may hold it for as long as a gate takes, and
        // waiting would freeze the pass; the next pass finds the task landed or
        // lands it.
        let _land = match integrate::try_lock_land_in(&layout, &repo_name, task) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                return Ok(StepReport::err(
                    "land",
                    task,
                    waiting_message(
                        "another command is landing this task; landing is retried next pass",
                    ),
                ));
            }
            Err(err) => return Err(LandFail::at(task, "taking the land lock", err)),
        };
        // What the pass planned from is older than whatever landed while this
        // one waited, so the log is read again under the lock.
        let fresh = ledger::load(&self.repo).ok().map(|(fresh, _)| fresh);
        self.land_task_locked(fresh.as_deref().unwrap_or(state), task, policy)
    }

    /// The landing itself, run with the task's land lock held and `state` read
    /// under it.
    fn land_task_locked(
        &self,
        state: &RunState,
        task: &str,
        policy: MergePolicy,
    ) -> Result<StepReport, LandFail> {
        let step = Step::Land {
            task: task.to_string(),
            policy,
        };
        let found = state
            .tasks
            .get(task)
            .ok_or_else(|| format!("no task {task:?} in this run"))?;
        if matches!(
            found.status,
            shprd_core::state::TaskStatus::Integrated | shprd_core::state::TaskStatus::Dropped
        ) || found.pr.as_ref().is_some_and(|pr| pr.merged)
        {
            // Already landed: record nothing and open no pull request.
            return Ok(StepReport::done(&step, "already landed", None));
        }
        shprd_core::rules::ready_to_land(found).map_err(|err| err.to_string())?;
        let attempt = found
            .latest_attempt()
            .ok_or_else(|| format!("task {task:?} has no attempt to land"))?;
        let run = state
            .run
            .as_ref()
            .ok_or_else(|| String::from("the run has not started"))?;
        // Whatever landed before this task is brought in first, so it lands on
        // the current base with its checks rerun on the result. A clean merge
        // whose own lines are unchanged keeps its review (re-pinned here) and
        // lands in this same step; a send-back ends the step.
        let updated = match self.update_if_behind(state, found, &self.update_target(run)) {
            Ok(updated) => updated,
            Err(DiskHeld) => {
                crate::snapshot::remember_land_hold(run, task, LAND_DISK_HOLD);
                return Ok(StepReport::done(
                    &step,
                    format!(
                        "{task}: held: the disk is too full to bring it up to date and re-check it"
                    ),
                    None,
                ));
            }
        };
        crate::snapshot::forget_land_hold(run);
        if updated {
            self.repin_unchanged(state);
            let again = ledger::load(&self.repo).ok().and_then(|(fresh, _)| {
                let ready = fresh
                    .tasks
                    .get(task)
                    .is_some_and(|task| shprd_core::rules::ready_to_land(task).is_ok());
                ready.then_some(fresh)
            });
            return match again {
                Some(fresh) => self.land_task_locked(&fresh, task, policy),
                None => Ok(StepReport::done(
                    &step,
                    format!("{task}: sent back: it did not hold up on what landed before it"),
                    None,
                )),
            };
        }
        let worktree = PathBuf::from(&attempt.worktree);
        let git = Git::new(&worktree);
        // The branch's tip, not the worktree's `HEAD` (see `land::tip_of_branch`).
        let head = land::task_tip(&self.repo, &worktree, &attempt.branch)
            .map_err(|err| LandFail::at(task, "reading the branch tip", err))?;
        // The tip read here is what this landing pushes and merges: it lands
        // only if it is the commit the review saw, under every policy (a task
        // accepted after a failed gate included), and an approval counts only
        // if it names it.
        shprd_core::rules::may_land(found, &head).map_err(|err| err.to_string())?;
        let approved = shprd_core::rules::approved_at(found, &head);
        let has_work = land::has_work(found);
        if self.local {
            return self.land_locally(
                &step,
                found,
                &attempt.branch,
                run,
                policy,
                approved,
                has_work,
                self.redo_follows(state, found),
            );
        }
        let base = run.base_branch.clone();
        let title = format!("{task}: {}", found.title);
        let body = write_body(
            &self.home,
            &run.run_id,
            task,
            &pr::task_pr_body_flagged(
                found,
                &shprd_git::changed::protected_for_task(&self.repo, Some(&self.home), state, found),
            ),
        )
        .map_err(|err| LandFail::at(task, "writing the pull request text", err))?;
        let forge = self.forge();
        let landing = Landing {
            task,
            branch: &attempt.branch,
            base: &base,
            tip: &head,
            title: &title,
            body: &body,
            has_work,
            checks_accepted: shprd_core::rules::accepted_failed_ci(found)
                || shprd_core::gate::checks_land_anyway(state, found),
        };
        let landed = match land::land(forge, &git, &landing, policy, approved) {
            Ok(landed) => landed,
            // A branch that clashes with what landed after it is closed out and
            // sent back for a fresh attempt: the planner does the sending.
            Err(err @ LandError::Conflict { .. }) => {
                // Not a failure: the clash is recorded as the gate the planner
                // sends the task back on, so this pass has done its job. It is
                // recorded first: a record the rules refuse must not leave a
                // pull request closed and nothing changed, or the next pass
                // opens and closes another one.
                let redone = self.redo_follows(state, found);
                let seq = self.record_conflict(found, &base, &err, redone)?;
                if let LandError::Conflict {
                    pr: Some(number), ..
                } = &err
                {
                    // Best effort: a pull request that cannot be closed is left
                    // for a human, and the new attempt opens its own.
                    if forge.close(*number, &stale_pr_comment(task)).is_ok() {
                        self.record_pr_closed(task, *number);
                    }
                }
                return Ok(StepReport::done(&step, conflict_message(task, &err), seq));
            }
            // Red CI under `checks`: the task goes back with the failing check's
            // name and log tail, as a failed `ci` gate the planner reads.
            Err(LandError::ChecksFailed { number }) => {
                let redone = self.redo_follows(state, found);
                let seq = self.record_ci_failure(found, forge, number, redone)?;
                return Ok(StepReport::done(
                    &step,
                    format!(
                        "{task}'s pull request checks failed; sent back with the failing check's log"
                    ),
                    seq,
                ));
            }
            Err(err) => return Err(land_fail(err, task)),
        };
        let seq = self.record_landing(state, task, &base, &landed)?;
        Ok(StepReport::done(
            &step,
            landed_line(task, &base, &landed),
            seq,
        ))
    }

    /// Lands a task into the run's integration branch, with no forge involved.
    ///
    /// The worktree is shprd's own integration worktree on
    /// `run.integration_branch`, so the user's checkout is never touched. The
    /// policy is the same one the forge path applies; `checks` reads the
    /// hand-in's own checks report because there is no CI to ask.
    #[expect(
        clippy::too_many_arguments,
        reason = "one local landing's whole input: the step, the task, its branch, the run, the policy and what the git read found"
    )]
    fn land_locally(
        &self,
        step: &Step,
        task: &Task,
        branch: &str,
        run: &shprd_core::state::RunInfo,
        policy: MergePolicy,
        approved: bool,
        has_work: bool,
        redone: bool,
    ) -> Result<StepReport, LandFail> {
        let repo_name = self
            .repo
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| {
                format!(
                    "cannot name the repository: {} has no last path component",
                    self.repo.display()
                )
            })?;
        // The integration worktree is the run lock's to guard: a hand-run
        // `shprd sync`, `gate`, `land` or `approve` holds it while it merges
        // there, and a second merge at the same time can rewind the first.
        // Waiting would hold the pass, so a busy lock ends this attempt and the
        // next pass lands the task.
        let layout = Layout::from_settings(&self.home, &self.repo);
        let _run_lock = match integrate::try_lock_run_in(&layout, &repo_name, &run.run_id) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                return Ok(StepReport::failed(
                    step,
                    waiting_message(
                        "another command is working in the integration worktree; landing is retried next pass",
                    ),
                ));
            }
            Err(err) => return Err(LandFail::at(&task.id, "taking the run lock", err)),
        };
        // A repository with no remote lands on the branch the person's own
        // checkout is on, so the work is in their folder without a manual merge.
        if let Some(target) = land::checkout_target(&self.repo, &run.integration_branch) {
            let landing = LocalLanding {
                task: &task.id,
                branch,
                base: &target,
                has_work,
            };
            let landed = match land::land_local_checkout(
                &self.repo,
                &landing,
                policy,
                approved,
                local_checks_passed(task),
            ) {
                Ok(landed) => landed,
                Err(err @ LandError::Conflict { .. }) => {
                    let seq = self.record_conflict(task, &target, &err, redone)?;
                    return Ok(StepReport::done(
                        step,
                        conflict_message(&task.id, &err),
                        seq,
                    ));
                }
                // The task stays Ready; the line says what is in the way.
                Err(LandError::CheckoutBusy { files }) => {
                    return Ok(StepReport::failed(
                        step,
                        waiting_message(&land::checkout_busy_words(&files)),
                    ));
                }
                Err(err) => return Err(land_fail(err, &task.id)),
            };
            let seq = self.record_local_landing(&task.id, &target, &landed)?;
            return Ok(StepReport::done(
                step,
                local_landed_line(&task.id, &target, &landed),
                seq,
            ));
        }
        let worktree = integrate::open_integration_branch(
            &self.repo,
            &layout,
            &repo_name,
            &run.run_id,
            &run.integration_branch,
            &run.base_branch,
        )
        .map_err(|err| open_fail(&task.id, &run.integration_branch, &err))?;
        self.record_integration_worktree(&worktree);
        let landing = LocalLanding {
            task: &task.id,
            branch,
            base: &run.integration_branch,
            has_work,
        };
        let result = land::land_local(
            &worktree,
            &landing,
            policy,
            approved,
            local_checks_passed(task),
        );
        // Whatever the landing did, the worktree lets go of the branch so the
        // person can `git switch` to it in their own checkout between lands.
        if let Err(err) = integrate::release_integration(&worktree) {
            tracing::warn!(%err, path = %worktree.path.display(), "could not detach the integration worktree");
        }
        let landed = match result {
            Ok(landed) => landed,
            Err(err @ LandError::Conflict { .. }) => {
                let seq = self.record_conflict(task, &run.integration_branch, &err, redone)?;
                return Ok(StepReport::done(
                    step,
                    conflict_message(&task.id, &err),
                    seq,
                ));
            }
            Err(err) => return Err(land_fail(err, &task.id)),
        };
        let seq = self.record_local_landing(&task.id, &run.integration_branch, &landed)?;
        Ok(StepReport::done(
            step,
            local_landed_line(&task.id, &run.integration_branch, &landed),
            seq,
        ))
    }

    /// Records a local landing's outcome once.
    ///
    /// A local landing has no pull request, so there is no `TaskPrOpened` to
    /// record. The outcome is idempotent for the same reason the forge path's
    /// is: a landing that finished moves the task to `Integrated`, and the
    /// planner then has nothing left to land.
    fn record_local_landing(
        &self,
        task: &str,
        base: &str,
        landed: &land::LocalLanded,
    ) -> Result<Option<u64>, String> {
        let Some(outcome) = landed.outcome() else {
            return Ok(None);
        };
        self.record_landed(task, base, landed.head(), None, outcome)
            .map(Some)
    }

    /// Records the run's integration worktree in the resource ledger, once, so
    /// the janitor can list it and take it away.
    fn record_integration_worktree(&self, worktree: &integrate::IntegrationWorktree) {
        let name = worktree.path.display().to_string();
        let held = ledger::load(&self.repo).is_ok_and(|(state, _)| {
            state
                .resources
                .get(&(ResourceKind::Worktree, name.clone()))
                .is_some_and(|record| record.status == ResourceStatus::Live)
        });
        if held {
            return;
        }
        let recorded = self.commit(EventKind::Resource {
            action: ResourceAction::Created,
            kind: ResourceKind::Worktree,
            name,
            task: None,
        });
        if let Err(err) = recorded {
            tracing::warn!(%err, "the integration worktree could not be recorded");
        }
    }

    /// Whether the planner will send `task` back after a landing failure
    /// recorded now: the failure counts against the landing allowance, and a
    /// spent allowance is a card for a person instead of a redo.
    fn redo_follows(&self, state: &RunState, task: &Task) -> bool {
        let (config, _) = self.pass_config();
        let allowed = shprd_core::gate::allowance(state, task, config.review.rounds);
        // The failure about to be recorded is one more spent landing round,
        // unless this attempt already ended on a failed landing.
        let counted = task.latest_attempt().is_some_and(|attempt| {
            attempt.gates.iter().any(|gate| {
                !gate.passed
                    && (gate.gate == shprd_core::rules::LANDING_CONFLICT_GATE
                        || gate.gate == shprd_core::rules::CI_FAILED_GATE)
            })
        });
        let spent = shprd_core::gate::failed_landing_rounds(task) + u32::from(!counted);
        spent < allowed
    }

    /// Records a landing that clashed with the integration branch as a failed
    /// `integrate` gate.
    ///
    /// The failed gate takes the task out of `Passed`, so the next pass does not
    /// try the same merge again, and it is what the planner reads to send the
    /// task back as a new attempt. The ledger note is not a question: nobody has
    /// to decide anything.
    fn record_conflict(
        &self,
        task: &Task,
        base: &str,
        err: &LandError,
        redone: bool,
    ) -> Result<Option<u64>, String> {
        let LandError::Conflict { files, .. } = err else {
            return Ok(None);
        };
        let attempt = task.attempts.last().map(|attempt| attempt.n).unwrap_or(1);
        // The failed gate and its note are one decision: written all or none,
        // so no reader sees the failure without the note that says what is
        // next. The note says "being redone" only when the planner will send
        // the task back; a spent allowance gets the planner's card instead.
        let mut events = vec![EventKind::GateFailed {
            task: task.id.clone(),
            attempt,
            gate: shprd_core::rules::LANDING_CONFLICT_GATE.to_string(),
            findings: vec![land::conflict_finding(base, files)],
            source: None,
        }];
        if redone {
            events.push(EventKind::Escalated {
                task: Some(task.id.clone()),
                body: conflict_message(&task.id, err),
                default_action: String::from("redo the task on top of the latest"),
            });
        }
        let seqs = self.commit_all(events)?;
        self.notify(seqs.last().copied());
        Ok(seqs.first().copied())
    }

    /// Records red CI as a failed `ci` gate whose findings name each failing
    /// check with its log tail, and closes the stale pull request.
    ///
    /// A verdict with no failing check named (a repository with no CI, a forge
    /// that cannot say) is not a failure to send back: it is reported and the
    /// next pass asks again.
    fn record_ci_failure(
        &self,
        task: &Task,
        forge: &dyn Forge,
        number: u64,
        redone: bool,
    ) -> Result<Option<u64>, String> {
        let names = forge
            .failing_checks(number)
            .map_err(|err| format!("could not read pull request {number}'s checks: {err}"))?;
        // A forge that says the checks failed but names none is not a failure
        // to send back: closing the pull request on it would redo work that may
        // be fine. It is reported, and the next pass asks again.
        if names.is_empty() {
            return Err(format!(
                "pull request {number}'s checks reported failing but none was named; not sending {} back",
                task.id
            ));
        }
        let findings: Vec<_> = names
            .iter()
            .map(|name| {
                let url = forge.failure_link(number, name).unwrap_or_default();
                let tail = forge.failure_log(number, name).unwrap_or_default();
                land::ci_finding(name, url.as_deref(), &tail)
            })
            .collect();
        let checks = names.join(", ");
        let attempt = task.attempts.last().map(|attempt| attempt.n).unwrap_or(1);
        // The failed gate and the coordinator's note are one decision: written
        // all or none. The note ("being redone") is only written when the
        // planner will send the task back; a spent allowance gets a card.
        let mut events = vec![EventKind::GateFailed {
            task: task.id.clone(),
            attempt,
            gate: shprd_core::rules::CI_FAILED_GATE.to_string(),
            findings,
            source: None,
        }];
        if redone {
            events.push(EventKind::Escalated {
                task: Some(task.id.clone()),
                body: format!(
                    "{} pull request {number}'s CI check failed ({checks}); it is being redone with the failing log in the new attempt's brief",
                    task.id
                ),
                default_action: String::from("redo the task with the failing check's log"),
            });
        }
        let seqs = self.commit_all(events)?;
        let failed = seqs.first().copied().unwrap_or_default();
        self.notify(seqs.last().copied());
        // Best effort: the new attempt opens its own pull request.
        let closed = forge.close(
            number,
            &format!(
                "{} is being redone because its CI checks failed; the new attempt opens its own pull request.",
                task.id
            ),
        );
        if closed.is_ok() {
            self.record_pr_closed(&task.id, number);
        }
        Ok(Some(failed))
    }

    /// Records that `task`'s pull request `number` was closed on the forge, so
    /// the log stops reading it as open. Best effort, like the close itself:
    /// the next pass reads the forge and finds no open pull request anyway.
    fn record_pr_closed(&self, task: &str, number: u64) {
        if let Ok(seq) = self.commit(EventKind::TaskPrClosed {
            task: task.to_string(),
            number,
        }) {
            self.notify(Some(seq));
        }
    }

    /// Records what a landing touched, once per pull request and outcome.
    fn record_landing(
        &self,
        state: &RunState,
        task: &str,
        base: &str,
        landed: &land::Landed,
    ) -> Result<Option<u64>, String> {
        let mut last = None;
        if let Some(found) = landed.pr() {
            let known = state.tasks.get(task).and_then(|task| task.pr.as_ref());
            let already =
                known.is_some_and(|known| known.number == found.number && known.head == found.head);
            if !already {
                // The pushed task branch is recorded so the janitor can delete
                // it from `origin` once this pull request merges.
                let live = matches!(
                    state
                        .resources
                        .get(&(ResourceKind::RemoteBranch, found.head.clone()))
                        .map(|record| record.status),
                    Some(shprd_core::state::ResourceStatus::Live)
                );
                if !live {
                    self.commit(EventKind::Resource {
                        action: ResourceAction::Created,
                        kind: ResourceKind::RemoteBranch,
                        name: found.head.clone(),
                        task: Some(task.to_string()),
                    })?;
                }
                let event = self.commit(EventKind::TaskPrOpened {
                    task: task.to_string(),
                    number: found.number,
                    url: found.url.clone(),
                    head: found.head.clone(),
                })?;
                last = Some(event);
                self.notify(Some(event));
            }
        }
        if let Some(outcome) = landed.outcome() {
            last = Some(self.record_landed(task, base, landed.head(), landed.number(), outcome)?);
        }
        Ok(last)
    }

    /// Records that a task landed, and closes the space that carried it.
    ///
    /// One record for all three ways a task lands — a forge merge, a local
    /// merge into the integration branch, and a merge someone made outside
    /// shprd — because the space question is the same for all of them: a landed
    /// task cannot come back to it. The close is logged when the host refuses,
    /// as the reviewer's is, since the landing is already in the log.
    fn record_landed(
        &self,
        task: &str,
        base: &str,
        head: &str,
        number: Option<u64>,
        outcome: LandOutcome,
    ) -> Result<u64, String> {
        let event = self.commit(EventKind::TaskLanded {
            task: task.to_string(),
            base: base.to_string(),
            head: head.to_string(),
            number,
            outcome,
        })?;
        self.notify(Some(event));
        self.close_worker_task(task);
        // A landing is what a repository's `after_land` hook runs after: it is
        // read from the repository's committed file and does nothing without one.
        if outcome.is_landed() {
            // Whatever way the task landed (shprd's own squash, merge or
            // rebase, or a merge made outside shprd), the hook gets the commit
            // that is on the base branch afterwards: its fetched tip. The
            // task's own head can be on no branch of the remote at all.
            match crate::after_land::landing_after(&self.repo, task, base) {
                Some(landing) => crate::after_land::landed(&self.repo, landing),
                None => tracing::warn!(
                    task,
                    base,
                    head,
                    "the tip of the base branch could not be read; no after_land hook runs"
                ),
            }
        }
        Ok(event)
    }

    /// Closes a landed task's space, logging a host that refuses.
    ///
    /// A close that fails is never fatal: the landing is recorded, and failing
    /// the step would report a merge that already happened as a failure. Run end
    /// sweeps whatever a refusal leaves behind.
    ///
    /// Returns whether the space is closed (or there was nothing to close).
    fn close_worker_task(&self, task: &str) -> bool {
        if let Some(close) = &self.close_worker
            && let Err(err) = close(&self.repo, task)
        {
            tracing::warn!(task, %err, "the task's space did not close after its landing");
            return false;
        }
        true
    }

    /// Records a merge the forge made outside shprd.
    fn mark_landed(
        &self,
        state: &RunState,
        task: &str,
        outcome: LandOutcome,
        head: Option<&str>,
        number: Option<u64>,
    ) -> Result<StepReport, String> {
        let step = Step::MarkLanded {
            task: task.to_string(),
            outcome,
            head: head.map(str::to_string),
            number,
        };
        let run = state
            .run
            .as_ref()
            .ok_or_else(|| String::from("the run has not started"))?;
        let known = state
            .tasks
            .get(task)
            .and_then(|task| task.pr.as_ref())
            .map(|pr| pr.head.clone());
        let head = head
            .map(str::to_string)
            .or(known)
            .or_else(|| {
                state
                    .tasks
                    .get(task)
                    .and_then(|task| task.latest_attempt())
                    .and_then(|attempt| attempt.report.as_ref())
                    .and_then(|report| report.commit.clone())
            })
            .ok_or_else(|| format!("no commit recorded for task {task:?}"))?;
        let number = number.or_else(|| {
            state
                .tasks
                .get(task)
                .and_then(|task| task.pr.as_ref())
                .map(|pr| pr.number)
        });
        let event = self.record_landed(task, &run.base_branch, &head, number, outcome)?;
        Ok(StepReport::done(
            &step,
            format!("{task} was merged outside shprd at {head}"),
            Some(event),
        ))
    }

    /// Records that a ready task waits on a human, once.
    fn needs_you(&self, task: &str, body: &str) -> Result<StepReport, String> {
        let step = Step::NeedsYou {
            task: task.to_string(),
            body: body.to_string(),
        };
        let event = self.commit(EventKind::Escalated {
            task: Some(task.to_string()),
            body: body.to_string(),
            default_action: format!("wait for a human to approve {task}"),
        })?;
        self.notify(Some(event));
        Ok(StepReport::done(&step, body.to_string(), Some(event)))
    }

    /// Appends one event under the log's lock and runs the binary's after-write
    /// step, exactly as a CLI verb does.
    fn commit(&self, kind: EventKind) -> Result<u64, String> {
        let event = ledger::commit(&self.repo, &self.actor, kind).map_err(|err| err.to_string())?;
        after_write(&self.after_write, &self.repo);
        Ok(event.seq)
    }

    /// Records what one cleanup action did, after the fact.
    ///
    /// The action's events go in as one batch. The removal already happened, so
    /// a batch the rules refuse is not the end of it: each event is then tried
    /// on its own, so the ledger still learns the parts it accepts, and each
    /// refusal is a warning.
    fn record_cleanup(&self, kinds: Vec<EventKind>, task: &str) {
        let Err(err) = self.commit_all(kinds.clone()) else {
            return;
        };
        if kinds.len() < 2 {
            tracing::warn!(%task, %err, "could not record a cleanup");
            return;
        }
        for kind in kinds {
            if let Err(err) = self.commit(kind) {
                tracing::warn!(%task, %err, "could not record a cleanup");
            }
        }
    }

    /// Appends `kinds` as one batch, all or none, and answers their sequences.
    fn commit_all(&self, kinds: Vec<EventKind>) -> Result<Vec<u64>, String> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let events =
            ledger::commit_batch(&self.repo, &self.actor, kinds).map_err(|err| err.to_string())?;
        after_write(&self.after_write, &self.repo);
        Ok(events.iter().map(|event| event.seq).collect())
    }

    /// The forge a landing drives.
    ///
    /// `shprd serve` hands the service the same one the `land` verb drives, so a
    /// scripted forge in a debug build is used by both paths.
    fn forge(&self) -> &dyn Forge {
        self.forge.as_ref()
    }

    /// Publishes a write to everyone waiting on the service.
    fn notify(&self, seq: Option<u64>) {
        if let Some(seq) = seq {
            self.hub.publish(seq);
        }
    }

    /// The log's last sequence now, for a step whose write happened elsewhere.
    fn last_seq(&self) -> Option<u64> {
        ledger::last_seq(&self.repo).ok()
    }
}

/// What one pass's fallback ladder read and planned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LadderPass {
    /// The actions to take, in task then agent order.
    actions: Vec<LadderAction>,
    /// Every task's provider cut, as the status rules read it.
    retries: BTreeMap<String, derived::ProviderCut>,
}

/// The ledger's memory of the ladder, rebuilt from the folded task records.
fn ladder_state(state: &RunState) -> LadderState {
    let mut ladder = LadderState::default();
    for (id, task) in &state.tasks {
        let entry = ladder.tasks.entry(id.clone()).or_default();
        for record in &task.fallbacks {
            match record.action {
                FallbackAction::Nudged => {
                    entry
                        .agents
                        .entry(record.agent.clone())
                        .or_default()
                        .nudged
                        .insert(record.cut.clone());
                }
                FallbackAction::GaveUp => {
                    entry
                        .agents
                        .entry(record.agent.clone())
                        .or_default()
                        .gave_up
                        .insert(record.cut.clone());
                }
                FallbackAction::Backup => {
                    entry.backups.push(BackupDone {
                        from: fallback::line_of(&record.agent, record.model.as_deref()),
                        to: fallback::line_of(
                            record.to_agent.as_deref().unwrap_or_default(),
                            record.to_model.as_deref(),
                        ),
                        started: record.started.unwrap_or(false),
                    });
                }
            }
        }
    }
    ladder
}

/// What a realign outcome writes about the run's diverged-branch card.
///
/// - `Kept`: one run-wide card naming the local-only commits, per distinct set.
///   An open card or a person's dismissal of the same words stands (a dismissal
///   sticks); only a card the engine itself retired is raised again.
/// - `Moved` or `Aligned`: the cause is gone, so every open card of the branch is
///   retired by the engine on this first pass.
/// - `Unchanged`: nothing was learned, so nothing is written.
fn diverged_events(branch: &str, outcome: &integrate::Realign, state: &RunState) -> Vec<EventKind> {
    let marker = diverged_marker(branch);
    match outcome {
        integrate::Realign::Kept(commits) => {
            let body = format!("{marker}: {}", commits.join("; "));
            if state.escalations.iter().any(|escalation| {
                escalation.body == body && !state.retired_needs.contains(&escalation.seq)
            }) {
                return Vec::new();
            }
            let default_action = format!(
                "push `{branch}` to the remote if those commits should land, or move it back \
                 with `git branch -f {branch} origin/{branch}` if they should not; shprd leaves \
                 the local branch as it is"
            );
            vec![EventKind::Escalated {
                task: None,
                body,
                default_action,
            }]
        }
        integrate::Realign::Moved | integrate::Realign::Aligned => state
            .escalations
            .iter()
            .filter(|escalation| {
                escalation.task.is_none()
                    && !escalation.by_agent
                    && escalation.body.starts_with(&marker)
                    && !state.dismissed_needs.contains(&escalation.seq)
            })
            .map(|escalation| EventKind::NeedDismissed {
                need: escalation.seq,
            })
            .collect(),
        integrate::Realign::Unchanged => Vec::new(),
    }
}

/// The words every "local branch has commits the remote lacks" card begins with.
fn diverged_marker(branch: &str) -> String {
    format!("The local `{branch}` has commits the remote lacks")
}

/// What every escalation body for a review the engine could not start begins
/// with.
///
/// It is the marker a later pass compares, so one failed review is one
/// escalation rather than one per pass.
fn review_failure_prefix(task: &str) -> String {
    format!("{task}: the engine's review did not start: ")
}

/// What every escalation body for a step that keeps failing begins with.
///
/// It names the task, the step and the attempt the failure was about, so the
/// next pass recognises its own card and writes no second one, a failure of a
/// different step is a card of its own, and a new attempt after the fix is a
/// card of its own too. It is shaped like
/// [`shprd_core::gate::send_back_failure_prefix`], so a board's staleness rule
/// reads it the same way: the card is history once a newer attempt exists.
pub fn repeated_failure_prefix(task: &str, step: &str, attempt: u32) -> String {
    format!(
        "{task}: its `{step}` step has failed the same way {} passes in a row ({}): ",
        pass::REPEATS_BEFORE_A_CARD,
        shprd_core::event::attempt_label(task, attempt)
    )
}

/// What a pass that could not ask the host records and the card says.
pub const HOST_UNKNOWN: &str = "the host could not be asked: starts, send-backs, clean-up and stall news were skipped; the rest of the pass ran";

/// How a run-wide card about an unreadable host begins.
pub const HOST_CARD_PREFIX: &str = "the host has not answered for 3 passes in a row: ";

/// How many attempts the task has had, as the fold counts them.
///
/// A repeated-failure card names it, so the card is about the attempt the
/// failure happened in and leaves the board when the work moves on.
fn attempt_of(state: &RunState, task: &str) -> u32 {
    state
        .tasks
        .get(task)
        .and_then(|task| task.latest_attempt().map(|attempt| attempt.n))
        .unwrap_or(0)
}

/// The log's spelling of a provider class.
fn provider_class(kind: CutKind) -> ProviderClass {
    match kind {
        CutKind::RateLimit => ProviderClass::RateLimit,
        CutKind::Quota => ProviderClass::Quota,
        CutKind::Auth => ProviderClass::Auth,
        CutKind::Overloaded => ProviderClass::Overloaded,
        CutKind::ModelNotFound => ProviderClass::ModelNotFound,
        CutKind::Other => ProviderClass::Other,
    }
}

/// Runs the binary's after-write step, ignoring its failure.
fn after_write(step: &Option<AfterWrite>, repo: &Path) {
    if let Some(step) = step {
        step.call(repo);
    }
}

/// Writes a task's pull-request body under shprd's home, never in the tree.
fn write_body(home: &Path, run: &str, task: &str, body: &str) -> Result<PathBuf, String> {
    let dir = home.join(".shprd").join("pr");
    std::fs::create_dir_all(&dir).map_err(|err| format!("creating {}: {err}", dir.display()))?;
    let path = dir.join(format!("{}-{}.md", file_stem(run), file_stem(task)));
    std::fs::write(&path, body).map_err(|err| format!("writing {}: {err}", path.display()))?;
    Ok(path)
}

/// An id reduced to something a file name can hold.
fn file_stem(id: &str) -> String {
    let stem: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if stem.is_empty() {
        String::from("task")
    } else {
        stem
    }
}

/// The line a landing prints, word for word what `shprd land` prints.
fn landed_line(task: &str, base: &str, landed: &land::Landed) -> String {
    match landed {
        land::Landed::Merged { pr, .. } => format!("merged {} (task {task})", pr.url),
        land::Landed::AlreadyMerged { pr: Some(pr), .. } => {
            format!("already merged {} (task {task})", pr.url)
        }
        land::Landed::AlreadyMerged { pr: None, .. } => format!("{task} is already in {base}"),
        land::Landed::SquashMerged { .. } => {
            format!("{task}'s work is already in {base}, as other commits")
        }
        land::Landed::NothingToMerge { .. } => {
            format!("nothing to merge: {task}'s branch has no work beyond {base}")
        }
        land::Landed::Waiting { pr, reason, .. } => {
            format!("{} ({})", reason.advice(task), pr.url)
        }
    }
}

/// The line a local landing prints.
fn local_landed_line(task: &str, base: &str, landed: &land::LocalLanded) -> String {
    match landed {
        land::LocalLanded::Merged { head } => {
            format!(
                "merged {task} into {base} at {}",
                &head[..head.len().min(7)]
            )
        }
        land::LocalLanded::AlreadyMerged { .. } => format!("{task} is already in {base}"),
        land::LocalLanded::SquashMerged { .. } => {
            format!("{task}'s work is already in {base}, as other commits")
        }
        land::LocalLanded::NothingToMerge { .. } => {
            format!("nothing to merge: {task}'s branch has no work beyond {base}")
        }
        land::LocalLanded::Waiting { reason, .. } => reason.local_advice(task),
    }
}

/// Whether the task's own hand-in says its checks passed.
///
/// A repository with no forge has no CI to ask, so the hand-in's checks are the
/// local report the `checks` policy reads.
fn local_checks_passed(task: &Task) -> bool {
    task.latest_attempt()
        .and_then(|attempt| attempt.report.as_ref())
        .is_some_and(|report| {
            !report.checks.is_empty()
                && report.checks.iter().all(|check| check.exit_code == Some(0))
        })
}

/// A landing error as a failure: the plain line, and the real cause for the log.
fn land_fail(err: LandError, task: &str) -> LandFail {
    LandFail {
        line: Some(err.plain(task)),
        cause: err.cause(),
    }
}

/// The words a landing that could not open the integration worktree starts its
/// failure with. A retry of that step cannot succeed until a person acts, and
/// [`escalate_repeated_failure`](Service::escalate_repeated_failure) reads this
/// to say so.
const OPEN_FAIL: &str = "git would not open shprd's integration worktree";

/// What a person can do about a step that keeps failing: a land that could not
/// open the integration worktree will not clear by itself, so it never says the
/// next pass retries it.
fn repeated_failure_action(step: &str, error: &str, state_dir: &Path) -> String {
    if step == "land" && error.contains(OPEN_FAIL) {
        format!(
            "this will not clear by itself: free the branch (switch the checkout that holds it to another branch) or start the run on another integration branch; the pass after that lands it. Git's own words are above; the full error is in the log of `shprd serve` and the pass record under {}",
            state_dir.display()
        )
    } else if step == "land" {
        String::from("the merge is tried again on the next pass")
    } else {
        format!("fix what the card names, then the engine retries `{step}` on its next pass")
    }
}

/// The failure of opening the integration worktree: git's own reason in the
/// line a person reads, and the full error for the log.
fn open_fail(task: &str, branch: &str, err: &integrate::IntegrateError) -> LandFail {
    let text = err.to_string();
    let reason = text
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or("no reason given");
    LandFail {
        line: Some(format!(
            "Couldn't merge {task}: {OPEN_FAIL} for {branch:?}: {reason}"
        )),
        cause: land::tail_lines(&format!("opening the integration worktree: {text}")),
    }
}

/// The one-paragraph message a worker gets when its landing clashed: the files
/// in conflict, the commits that landed in between, and the only thing asked of
/// it. One paragraph, because it is typed into the worker's prompt as one turn.
pub fn clash_message(task: &str, attempt: u32, brief: &shprd_git::land::ClashBrief) -> String {
    let files = if brief.files.is_empty() {
        String::from("the files your change touches")
    } else {
        brief.files.join(", ")
    };
    let landed = if brief.landed.is_empty() {
        String::from("work that landed after you branched")
    } else {
        brief.landed.join("; ")
    };
    format!(
        "shprd: task {task} clashed with the base when it was about to land. Files in conflict: \
         {files}. Commits that landed in between: {landed}. Merge `{base}` into your branch (do \
         not rebase), resolve the conflicts keeping both sides' work, change nothing else, run the checks \
         again, commit, and hand in again with `shprd agent report --task {task} --attempt \
         {attempt} --status completed --summary <one line>` as your brief says. Rebasing would \
         rewrite commits the review already read, so merge instead. The earlier review stands \
         for the rest; only your resolution is reviewed again.",
        base = brief.base_ref
    )
}

/// What a clashing landing says: the plain sentence, then the files.
fn conflict_message(task: &str, err: &LandError) -> String {
    match err {
        LandError::Conflict { files, .. } if !files.is_empty() => format!(
            "{} (files in conflict: {})",
            err.plain(task),
            files.join(", ")
        ),
        _ => err.plain(task),
    }
}

/// What the stale pull request is closed with.
fn stale_pr_comment(task: &str) -> String {
    format!(
        "{task} clashed with work that landed after it was cut. It is being redone on top \
         of the latest, and the new attempt opens its own pull request."
    )
}

/// The settle window `tasks.news_settle_secs` names, in ms, when some settings
/// layer other than the built-in one sets it.
///
/// [`None`] leaves the window the news desk was wired with, so a caller that
/// handed a pass its own desk (a test, say) keeps it until someone sets the key.
pub fn settle_override_ms(home: &Path, repo: &Path) -> Option<u64> {
    use shprd_core::settings::{Key, Source, TaskKey};

    let loaded = shprd_core::settings::Loaded::read(home, Some(repo)).ok()?;
    let resolved = loaded.resolve(None);
    let named = resolved
        .get(&Key::Task(TaskKey::NewsSettleSecs))
        .is_some_and(|sourced| sourced.source != Source::BuiltIn);
    named.then(|| resolved.tasks().news_settle_secs.saturating_mul(1_000))
}

/// The config a pass runs under, and how long the loop should wait before the
/// next one.
///
/// `tasks.merge`, `tasks.max_running`, the review rounds and must-fix are what
/// the person sees in the brief's Settings block and in `shprd settings show`,
/// so they are what the pass must act on. Only a key a layer actually names
/// wins: a settings file that says nothing about the merge policy leaves the
/// resolved config's own answer standing, which is what a test that hands a pass
/// its config directly expects. The settings resolution already reads the old
/// `config.toml` keys as its lowest named layer, so a run whose person has not
/// migrated keeps the values its config file asks for. A settings file that
/// cannot be read is not a reason to stop the pass: the resolved config's own
/// values stand, and the next pass reads the file again.
///
/// The interval is returned beside the config because it is the one workflow
/// value that is not the pass's own business: `tasks.tick_secs` decides how long
/// the *loop* waits, so the loop has to be told what this pass read (M10 gate bug
/// 4). It comes back `None` when no settings layer names it, so a service started
/// with a `[tick] interval_secs` keeps that value. `shprd serve` calls this too,
/// so the banner prints the interval the first pass will act on rather than only
/// the one its config file named.
pub fn pass_config(home: &Path, repo: &Path, base: &Config) -> (Config, Option<u64>) {
    use shprd_core::settings::{Key, Source, TaskKey};

    let Ok(loaded) = shprd_core::settings::Loaded::read(home, Some(repo)) else {
        return (base.clone(), None);
    };
    let resolved = loaded.resolve(None);
    let tasks = resolved.tasks();
    // Every key resolves, because the built-in layer sets them all: a key is
    // "set" only when a layer other than the defaults named it.
    let named = |key: TaskKey| {
        resolved
            .get(&Key::Task(key))
            .is_some_and(|sourced| sourced.source != Source::BuiltIn)
    };
    let mut config = base.clone();
    let mut interval = None;
    if named(TaskKey::MaxRunning) {
        config.tick.max_running = tasks.max_running;
    }
    // Without worktrees every task would work in the one checkout, so the pass
    // starts them one at a time whatever `tasks.max_running` says.
    if !tasks.worktrees {
        config.tick.max_running = config.tick.max_running.min(1);
    }
    // The review's policy is what the send-back and the out-of-rounds card are
    // decided by, so the person's own answer to the brief's `Review rounds` line
    // is what the pass must act on.
    if named(TaskKey::ReviewRounds) {
        config.review.rounds = tasks.review_rounds;
    }
    if named(TaskKey::MustFix) {
        config.review.must_fix = tasks.must_fix;
    }
    if named(TaskKey::TickSecs) {
        config.tick.interval_secs = tasks.tick_secs;
        interval = Some(tasks.tick_secs);
    }
    (config, interval)
}

/// Maps the eight derived words onto the planner's phase.
fn phase_of(status: DerivedStatus) -> Phase {
    match status {
        DerivedStatus::ToDo => Phase::ToDo,
        DerivedStatus::Scheduled => Phase::Scheduled,
        DerivedStatus::Queued => Phase::Queued,
        DerivedStatus::Working => Phase::Working,
        DerivedStatus::NeedsYou => Phase::NeedsYou,
        DerivedStatus::Ready => Phase::Ready,
        DerivedStatus::Merging => Phase::Merging,
        DerivedStatus::Done => Phase::Done,
    }
}

/// What the name of a pass-in-flight marker file begins with. The service keeps
/// one such file in its state directory while a pass runs, so `shprd service
/// restart` does not stop the service in the middle of a landing.
pub const PASS_MARKER_PREFIX: &str = "pass-in-flight-";

/// The marker file for `repo`'s pass.
fn pass_marker(state_dir: &Path, repo: &Path) -> PathBuf {
    let name = crate::service::repo_dir_in(state_dir, repo)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    state_dir.join(format!("{PASS_MARKER_PREFIX}{name}"))
}

/// Holds a pass's marker file for as long as it lives, even through a panic.
struct PassMarker(PathBuf);

impl PassMarker {
    fn set(path: PathBuf) -> Self {
        let _ = std::fs::write(&path, std::process::id().to_string());
        Self(path)
    }
}

impl Drop for PassMarker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Runs one pass every `interval`, never two at once.
///
/// The loop holds one [`tokio::sync::Mutex`] permit for a whole pass, so a tick
/// that is slow — a landing that waits on a push — delays the next one instead
/// of running beside it. A pass that fails to read the log is logged and the
/// loop carries on: the run is still there when the next one looks.
///
/// `interval` is only the starting wait: the settings are read on every pass, so
/// a person who sets `tasks.tick_secs` (or the older `[tick] interval_secs`) gets
/// it on the wait after the next pass with no restart (M10 gate bug 4). Each
/// pass answers the interval it read in
/// [`TickReport::interval_secs`](crate::tick::TickReport::interval_secs), and the
/// loop sleeps that, falling back to `interval` when the pass named none.
pub async fn run(
    worker: Arc<Worker>,
    interval: Duration,
    notice: Option<crate::service::PassNotice>,
    shutdown: impl std::future::Future<Output = ()> + Send,
) {
    let permit = Arc::new(tokio::sync::Mutex::new(()));
    let marker = pass_marker(&worker.state_dir, &worker.repo);
    // A marker left by a service that died mid-pass says nothing about this one.
    let _ = std::fs::remove_file(&marker);
    // A request left by a verb before this service started is answered by the
    // first pass, which runs at once anyway.
    take_tick_request(&worker.repo);
    let mut wait = interval;
    tokio::pin!(shutdown);
    loop {
        let running = Arc::clone(&worker);
        let held = Arc::clone(&permit);
        let marker = marker.clone();
        // The pass blocks (a fold, an fsync, a push), so it runs off the reactor.
        let mut pass = tokio::task::spawn_blocking(move || {
            let _held = held.blocking_lock();
            let _marker = PassMarker::set(marker);
            // An answer file with no logged event (a failed commit whose undo
            // failed too) is recorded on every pass, not only at start.
            crate::actions::reconcile_answers(&running.repo);
            running.tick()
        });
        tokio::select! {
            joined = &mut pass => match joined {
                Ok(Ok(report)) => {
                    tracing::info!(
                        steps = report.steps.len(),
                        ok = report.ok(),
                        "tick pass finished"
                    );
                    wait = report.next_interval(interval);
                    if let Some(notice) = &notice {
                        notice(&report);
                    }
                }
                Ok(Err(err)) => tracing::warn!(%err, "tick pass could not read the run"),
                Err(err) => tracing::warn!(%err, "tick pass did not finish"),
            },
            _ = &mut shutdown => {
                // A pass already running is allowed to finish: it may be in the
                // middle of a landing, and stopping it would leave a pull
                // request nobody recorded.
                // The loop waits for it, so the service does not remove its
                // record and release the state lock under a pass still writing
                // (NS31).
                tracing::info!("tick stopping after the pass in flight");
                let _ = (&mut pass).await;
                return;
            }
        }
        tokio::select! {
            _ = wait_for_next_pass(&worker.repo, wait) => {}
            _ = &mut shutdown => return,
        }
    }
}

/// The file whose presence asks the service for a pass now.
fn tick_request_file(repo: &Path) -> PathBuf {
    repo.join(".shprd").join("tick-request")
}

/// Asks the service that serves `repo` for a pass at once, instead of at the
/// end of its interval.
///
/// A task added or released by another process (the coordinator's `shprd agent
/// task add`) should start now, not up to a tick later, and nobody should have
/// to run `shprd tick` to make it. The request is a file in the repository's
/// own `.shprd` folder, which the service and every verb already agree on; the
/// service's wait polls it. It writes nothing when no service has ever served
/// the repository (no `.shprd/engine.lock`), so a repository with no service
/// is left as it was. A failure to write is not the caller's: the interval
/// still starts the task.
pub fn request_tick(repo: &Path) {
    let dir = repo.join(".shprd");
    if !dir.join("engine.lock").exists() {
        return;
    }
    let _ = std::fs::write(tick_request_file(repo), b"");
}

/// Whether a pass was asked for, clearing the request.
fn take_tick_request(repo: &Path) -> bool {
    std::fs::remove_file(tick_request_file(repo)).is_ok()
}

/// How often the wait between passes looks for a request.
const REQUEST_POLL: Duration = Duration::from_millis(250);

/// Waits out `wait`, or less when [`request_tick`] is called.
async fn wait_for_next_pass(repo: &Path, wait: Duration) {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if take_tick_request(repo) {
            return;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return;
        }
        tokio::time::sleep(REQUEST_POLL.min(deadline - now)).await;
    }
}

/// What a card's status line begins with while a step is refused.
pub(crate) const WAITING_PREFIX: &str = "Waiting: ";

/// The status line for a step that failed with `reason`.
fn waiting_message(reason: &str) -> String {
    let line = format!(
        "{WAITING_PREFIX}{}",
        reason.split_whitespace().collect::<Vec<_>>().join(" ")
    );
    if line.chars().count() <= shprd_core::event::ENGINE_STATUS_MAX_CHARS {
        return line;
    }
    let mut capped: String = line
        .chars()
        .take(shprd_core::event::ENGINE_STATUS_MAX_CHARS - 1)
        .collect();
    capped.push('\u{2026}');
    capped
}

/// The branch tips of the tasks that could land, as one pass reads them.
pub(crate) struct Tips {
    /// Each readable tip, by task id.
    pub tips: BTreeMap<String, String>,
    /// The tasks that must not land at their tip: it is not the commit their
    /// review saw ([`shprd_core::rules::may_land`]), or it could not be read.
    pub moved: BTreeSet<String>,
    /// The tasks whose tip could not be read, with git's reason.
    pub unreadable: Vec<(String, String)>,
}

/// Reads the branch tip of every task that could land (not landed, and
/// [`shprd_core::rules::ready_to_land`]), a passed task and a failure a person
/// accepted alike.
///
/// The tip is the commit a landing pushes, so it is what the planner and the
/// board judge an approval and a review by. A tip git cannot read counts as
/// moved: it may be a commit made after the review, so the land waits until it
/// reads and matches.
pub(crate) fn read_tips(repo: &Path, state: &RunState) -> Tips {
    let mut read = Tips {
        tips: BTreeMap::new(),
        moved: BTreeSet::new(),
        unreadable: Vec::new(),
    };
    for task in state.tasks.values().filter(|task| {
        !matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped)
            && shprd_core::rules::ready_to_land(task).is_ok()
    }) {
        let Some(attempt) = task.latest_attempt() else {
            continue;
        };
        match land::task_tip(repo, Path::new(&attempt.worktree), &attempt.branch) {
            Ok(tip) => {
                if shprd_core::rules::moved_after_review(task, &tip) {
                    read.moved.insert(task.id.clone());
                }
                read.tips.insert(task.id.clone(), tip);
            }
            Err(err) => {
                read.moved.insert(task.id.clone());
                read.unreadable.push((task.id.clone(), err.to_string()));
            }
        }
    }
    read
}

/// The forge's word on each task `wants` asks about and that has a branch,
/// each timed at the commit a landing would push (`tips`).
fn collect_pr_facts(
    facts: &dyn FactsSource,
    state: &RunState,
    wants: impl Fn(TaskStatus) -> bool,
    tips: &BTreeMap<String, String>,
) -> BTreeMap<String, PrFacts> {
    let mut prs = BTreeMap::new();
    for (id, task) in &state.tasks {
        if task.latest_attempt().is_none() || !wants(task.status) {
            continue;
        }
        if let Some(found) = facts.pr_at(task, state, tips.get(id).map(String::as_str)) {
            prs.insert(id.clone(), found);
        }
    }
    prs
}

/// Whether the forge is asked about a task in `status` this pass.
///
/// A landed or dropped task has no pull request question left: the planner
/// reads facts only for the rest (NC6), and asking the forge about each
/// finished task cost a `gh pr list` every pass for ever.
fn wants_forge_facts(status: TaskStatus) -> bool {
    !matches!(status, TaskStatus::Integrated | TaskStatus::Dropped)
}

/// The re-pin `task` is owed, if its branch only merged the integration branch
/// since its review: the review's commit moves to the tip, so the work is not
/// held as changed (and an Accept of it stands). `None` when the branch has not
/// moved past its review, or moved by anything but a merge of the base, or git
/// cannot tell.
pub(crate) fn repin_event(
    repo: &Path,
    local: bool,
    state: &RunState,
    task: &Task,
) -> Option<EventKind> {
    let run = state.run.as_ref()?;
    let (attempt, reviewed) = (
        task.latest_attempt()?,
        shprd_core::rules::reviewed_head(task)?,
    );
    let tip = land::task_tip(repo, Path::new(&attempt.worktree), &attempt.branch).ok()?;
    if !shprd_core::rules::moved_after_review(task, &tip) {
        return None;
    }
    // The branch tasks land onto, as fresh as it is known: the merge the
    // engine made brought in exactly this; or the run's integration branch.
    let target = if local {
        land::checkout_target(repo, &run.integration_branch)
            .unwrap_or_else(|| run.integration_branch.clone())
    } else {
        run.base_branch.clone()
    };
    let bases = [
        shprd_git::sync::freshest_base(&Git::new(repo), &target),
        run.integration_branch.clone(),
    ];
    let unchanged = bases.iter().any(|base| {
        matches!(
            shprd_git::changed::only_base_merged_since(
                Path::new(&attempt.worktree),
                base,
                reviewed,
                &tip,
            ),
            Ok(true)
        )
    });
    unchanged.then(|| EventKind::ReviewRepinned {
        task: task.id.clone(),
        attempt: attempt.n,
        from: reviewed.to_string(),
        head: tip,
    })
}

#[cfg(test)]
mod forge_skip_tests {
    use super::wants_forge_facts;
    use shprd_core::state::TaskStatus;

    #[test]
    fn finished_tasks_are_not_asked_about_on_the_forge() {
        for (status, asked) in [
            (TaskStatus::Queued, true),
            (TaskStatus::Working, true),
            (TaskStatus::Reported, true),
            (TaskStatus::Passed, true),
            (TaskStatus::Failed, true),
            (TaskStatus::Integrated, false),
            (TaskStatus::Dropped, false),
        ] {
            assert_eq!(wants_forge_facts(status), asked, "{status:?}");
        }
    }
}

#[cfg(test)]
mod waiting_tests {
    use super::{OPEN_FAIL, open_fail, repeated_failure_action, waiting_message};

    #[test]
    fn another_refusal_carries_its_reason_capped() {
        assert_eq!(waiting_message("no host"), "Waiting: no host");
        assert!(waiting_message(&"x".repeat(500)).chars().count() <= 120);
    }

    #[test]
    fn an_unfixable_open_failure_never_says_it_is_tried_again() {
        let err = shprd_git::integrate::IntegrateError::Git(shprd_git::git::GitError::Failed {
            args: vec![String::from("worktree"), String::from("add")],
            code: Some(128),
            stderr: String::from("fatal: 'prototype' is already checked out at '/repo'"),
        });
        let line = open_fail("T1", "prototype", &err).line.unwrap_or_default();
        let dir = std::path::Path::new("/state");
        let action = repeated_failure_action("land", &line, dir);
        assert!(!action.contains("tried again"), "{action}");
        assert!(action.contains("will not clear by itself"), "{action}");
        assert!(action.contains("/state"), "{action}");
        let other = repeated_failure_action("land", "Couldn't merge T1: boom", dir);
        assert!(other.contains("tried again on the next pass"), "{other}");
    }

    #[test]
    fn a_failed_open_of_the_integration_worktree_says_gits_reason_and_that_a_retry_cannot_fix_it() {
        let err = shprd_git::integrate::IntegrateError::Git(shprd_git::git::GitError::Failed {
            args: vec![String::from("worktree"), String::from("add")],
            code: Some(128),
            stderr: String::from(
                "Preparing worktree (checking out 'prototype')\nfatal: 'prototype' is already checked out at '/repo'",
            ),
        });
        let fail = open_fail("T1", "prototype", &err);
        let line = fail.line.unwrap_or_default();
        assert!(line.starts_with("Couldn't merge T1: "), "{line}");
        assert!(line.contains(OPEN_FAIL), "{line}");
        assert!(line.contains("already checked out at '/repo'"), "{line}");
        assert!(!line.contains("in the shprd log"), "{line}");
        assert!(fail.cause.contains("opening the integration worktree"));
    }
}

#[cfg(test)]
mod diverged_tests {
    use super::diverged_events;
    use shprd_core::event::EventKind;
    use shprd_core::state::{Escalation, RunState};
    use shprd_git::integrate::Realign;

    const BODY: &str = "The local `main` has commits the remote lacks: abc1234 fix";

    fn card(seq: u64) -> Escalation {
        Escalation {
            task: None,
            body: BODY.to_string(),
            default_action: "push".to_string(),
            seq,
            by_agent: false,
            at_ms: 0,
        }
    }

    fn kept() -> Realign {
        Realign::Kept(vec!["abc1234 fix".to_string()])
    }

    #[test]
    fn a_diverged_ref_raises_one_card_and_the_same_set_is_not_told_again() {
        let mut state = RunState::default();
        let first = diverged_events("main", &kept(), &state);
        assert!(
            matches!(&first[..], [EventKind::Escalated { task: None, body, .. }] if body == BODY)
        );
        std::sync::Arc::make_mut(&mut state.escalations).push(card(5));
        assert!(diverged_events("main", &kept(), &state).is_empty());
    }

    #[test]
    fn a_dismissal_sticks_for_the_same_commits_and_a_new_set_is_a_new_card() {
        let mut state = RunState::default();
        std::sync::Arc::make_mut(&mut state.escalations).push(card(5));
        state.dismissed_needs.insert(5);
        assert!(diverged_events("main", &kept(), &state).is_empty());
        let other = Realign::Kept(vec!["def5678 other".to_string()]);
        assert_eq!(diverged_events("main", &other, &state).len(), 1);
    }

    #[test]
    fn the_engine_retires_the_card_once_the_cause_is_gone() {
        let mut state = RunState::default();
        std::sync::Arc::make_mut(&mut state.escalations).push(card(5));
        for gone in [Realign::Moved, Realign::Aligned] {
            let events = diverged_events("main", &gone, &state);
            assert!(matches!(
                &events[..],
                [EventKind::NeedDismissed { need: 5 }]
            ));
        }
        // Not learned anything: nothing is written.
        assert!(diverged_events("main", &Realign::Unchanged, &state).is_empty());
        // Already dismissed: not dismissed twice.
        state.dismissed_needs.insert(5);
        assert!(diverged_events("main", &Realign::Aligned, &state).is_empty());
    }

    #[test]
    fn a_card_the_engine_retired_is_raised_again_when_the_cause_returns() {
        let mut state = RunState::default();
        std::sync::Arc::make_mut(&mut state.escalations).push(card(5));
        state.dismissed_needs.insert(5);
        state.retired_needs.insert(5);
        assert_eq!(diverged_events("main", &kept(), &state).len(), 1);
    }
}

/// First sighting of each unreadable findings file, by path and mtime.
type BadSeen = std::sync::Mutex<BTreeMap<PathBuf, (std::time::SystemTime, std::time::Instant)>>;

fn bad_seen() -> &'static BadSeen {
    static SEEN: std::sync::OnceLock<BadSeen> = std::sync::OnceLock::new();
    SEEN.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()))
}

/// When the task's latest review was requested (milliseconds since the epoch);
/// a findings file counts only when written at or after it.
fn review_requested_at(task: &Task) -> u64 {
    task.latest_attempt()
        .and_then(|attempt| attempt.reviews.last())
        .map_or(0, |request| request.at_ms)
}

/// How long this service has seen `path` unreadable at its current mtime.
///
/// A rewritten file (new mtime) starts the wait again.
fn bad_findings_age(path: &Path) -> std::time::Duration {
    let modified = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    let Ok(mut seen) = bad_seen().lock() else {
        return std::time::Duration::ZERO;
    };
    let entry = seen
        .entry(path.to_path_buf())
        .or_insert_with(|| (modified, std::time::Instant::now()));
    if entry.0 != modified {
        *entry = (modified, std::time::Instant::now());
    }
    entry.1.elapsed()
}

/// Pretends the service first saw `path`'s bad findings `by` ago (tests only).
#[doc(hidden)]
pub fn backdate_bad_findings(path: &Path, by: std::time::Duration) {
    if let Ok(mut seen) = bad_seen().lock()
        && let Some(entry) = seen.get_mut(path)
        && let Some(earlier) = entry.1.checked_sub(by)
    {
        entry.1 = earlier;
    }
}

#[cfg(test)]
mod coordinator_nudge_tests {
    use super::*;

    #[test]
    fn the_nudge_memory_keeps_one_cut_per_repository() {
        let repo = Path::new("/private/tmp/shprd-nudge-prune-test-repo");
        for n in 0..50 {
            remember_coordinator_nudge(repo, &format!("cut-{n}"));
        }
        assert!(coordinator_nudged(repo, "cut-49"));
        assert!(!coordinator_nudged(repo, "cut-0"), "an older cut is pruned");
        let held = coordinator_nudges()
            .lock()
            .map(|set| {
                set.iter()
                    .filter(|entry| entry.starts_with("/private/tmp/shprd-nudge-prune-test-repo|"))
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(held, 1);
    }
}

#[cfg(test)]
mod tick_request_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn a_repository_no_service_served_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        request_tick(dir.path());
        assert!(!dir.path().join(".shprd").exists());
        assert!(!take_tick_request(dir.path()));
    }

    #[tokio::test]
    async fn a_request_ends_the_wait_and_is_spent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".shprd")).unwrap();
        std::fs::write(dir.path().join(".shprd").join("engine.lock"), b"").unwrap();
        request_tick(dir.path());
        let began = std::time::Instant::now();
        wait_for_next_pass(dir.path(), Duration::from_secs(30)).await;
        assert!(began.elapsed() < Duration::from_secs(5));
        assert!(!take_tick_request(dir.path()), "the request is spent");
    }

    #[tokio::test]
    async fn without_a_request_the_wait_runs_its_course() {
        let dir = tempfile::tempdir().unwrap();
        let began = std::time::Instant::now();
        wait_for_next_pass(dir.path(), Duration::from_millis(300)).await;
        assert!(began.elapsed() >= Duration::from_millis(290));
    }
}

#[cfg(test)]
mod pass_marker_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn the_marker_lives_while_a_pass_runs_and_goes_after_even_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let path = pass_marker(dir.path(), Path::new("/some/repo"));
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(PASS_MARKER_PREFIX)
        );
        {
            let _held = PassMarker::set(path.clone());
            assert!(path.exists());
        }
        assert!(!path.exists());
        let again = path.clone();
        let panicked = std::panic::catch_unwind(move || {
            let _held = PassMarker::set(again);
            panic!("a pass that panics");
        });
        assert!(panicked.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn a_program_the_host_cannot_report_stays_working() {
        assert_eq!(
            overlay_activity(Some(&None), None, None, 0),
            Some(Activity::Working),
            "an unreported program is at work, not waiting for a reply"
        );
        assert_eq!(
            overlay_activity(Some(&Some(Activity::Blocked)), None, None, 0),
            Some(Activity::Blocked)
        );
        assert_eq!(
            overlay_activity(None, Some(5), None, 0),
            Some(Activity::Idle)
        );
        assert_eq!(
            overlay_activity(None, None, None, 0),
            Some(Activity::Working)
        );
    }

    #[test]
    fn an_unreported_worker_whose_record_is_still_reads_idle() {
        let quiet = shprd_views::news::QUIET_MS;
        let now = 10 * quiet;
        assert_eq!(
            overlay_activity(Some(&None), None, Some(now - quiet), now),
            Some(Activity::Idle),
            "a record still for the quiet time is a wedged or finished worker"
        );
        assert_eq!(
            overlay_activity(Some(&None), None, Some(now - 1_000), now),
            Some(Activity::Working),
            "a record written a second ago is a worker at work"
        );
    }
}

#[cfg(test)]
mod ask_shrink_tests {
    use std::collections::BTreeSet;

    use super::ask_set_shrank;

    fn set(ids: &[&str]) -> BTreeSet<(String, String)> {
        ids.iter()
            .map(|id| ("T1".to_string(), (*id).to_string()))
            .collect()
    }

    /// NS17: an ask that left the open set is a change; a new one is not.
    #[test]
    fn a_shrinking_open_set_is_a_change() {
        assert!(ask_set_shrank(&set(&["a", "b"]), &set(&["a"])));
        assert!(!ask_set_shrank(&set(&["a"]), &set(&["a", "b"])));
        assert!(!ask_set_shrank(&set(&["a"]), &set(&["a"])));
    }
}

#[cfg(test)]
mod forge_calls_tests {
    use super::*;
    use shprd_core::event::{Actor, Event};
    use shprd_git::forge::{Forge, ForgeError, Pr, PrStatus};
    use std::sync::atomic::{AtomicU64, Ordering};

    /// A forge that answers "nothing open, nothing merged" and counts every call,
    /// as a fake `gh` that records its argv would.
    #[derive(Default)]
    struct Recording(AtomicU64);

    impl Forge for Recording {
        fn find_open(&self, _head: &str) -> Result<Option<Pr>, ForgeError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }
        fn create(&self, _: &str, _: &str, _: &str, _: &Path) -> Result<Pr, ForgeError> {
            unreachable!("not used")
        }
        fn edit_body(&self, _: u64, _: &Path) -> Result<(), ForgeError> {
            unreachable!("not used")
        }
        fn status(&self, _: u64) -> Result<PrStatus, ForgeError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            unreachable!("no task here has a known pull request")
        }
        fn merge(&self, _: u64, _: &str) -> Result<(), ForgeError> {
            unreachable!("not used")
        }
    }

    /// A state with `open` working tasks and `finished` landed ones, each with
    /// one attempt and so a branch.
    fn state(open: u32, finished: u32) -> Result<RunState, shprd_core::rules::RuleError> {
        let mut events = vec![Event {
            seq: 1,
            at_ms: 1,
            actor: Actor::Engine,
            kind: EventKind::RunStarted {
                run_id: "run-1".to_string(),
                repo: "/tmp/repo".to_string(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m1".to_string(),
            },
        }];
        for n in 0..open + finished {
            let task = format!("T{n}");
            for kind in [
                EventKind::TaskAdded {
                    task: task.clone(),
                    title: task.clone(),
                    scope: Vec::new(),
                    acceptance: vec!["it runs".to_string()],
                    tags: Vec::new(),
                    skills: Vec::new(),
                    deps: Vec::new(),
                },
                EventKind::Spawned {
                    task: task.clone(),
                    attempt: 1,
                    agent: "claude".to_string(),
                    model: None,
                    worktree: format!("/w/{task}"),
                    branch: format!("b/{task}"),
                },
            ] {
                let seq = events.len() as u64 + 1;
                events.push(Event {
                    seq,
                    at_ms: seq,
                    actor: Actor::Engine,
                    kind,
                });
            }
        }
        let mut state = RunState::fold(&events)?;
        for n in open..open + finished {
            if let Some(task) = state.tasks.get_mut(&format!("T{n}")) {
                std::sync::Arc::make_mut(task).status = TaskStatus::Integrated;
            }
        }
        Ok(state)
    }

    /// NC6, measured with a recording forge: 5 open and 40 landed tasks, one
    /// idle pass, before (every task asked) and after (finished ones skipped).
    /// At the tick's 15 s default that is 240 passes an hour.
    #[test]
    fn an_idle_pass_costs_forge_calls_only_for_open_tasks() {
        let state = state(5, 40).unwrap_or_else(|err| panic!("{err}"));
        let count = |wants: fn(TaskStatus) -> bool| {
            let forge = Arc::new(Recording::default());
            let facts = LiveFacts::new(forge.clone(), Arc::new(|_| BTreeSet::new()));
            let _ = collect_pr_facts(&facts, &state, wants, &BTreeMap::new());
            forge.0.load(Ordering::SeqCst)
        };
        let before = count(|_| true);
        let after = count(wants_forge_facts);
        eprintln!(
            "forge calls per idle pass: before {before}, after {after}; per idle hour at 15 s: \
             before {}, after {}",
            before * 240,
            after * 240
        );
        assert_eq!(before, 45);
        assert_eq!(after, 5);
    }

    #[test]
    fn the_checks_wait_clock_round_trips_through_its_file() {
        let mut seen = BTreeMap::new();
        seen.insert("A".to_string(), ("abc123".to_string(), 1_234_u64, 2_usize));
        seen.insert("B".to_string(), ("def456".to_string(), 99, 0));
        assert_eq!(parse_clock(&render_clock(&seen)), Some(seen));
        assert_eq!(parse_clock("garbage"), None);
    }

    /// A restart keeps the wait: a second `LiveFacts` on the same file reads the
    /// time the first one stamped, where one with no file starts the wait again.
    #[test]
    fn the_checks_wait_clock_survives_a_restart() {
        let state = state(1, 0).unwrap_or_else(|err| panic!("{err}"));
        let task = state.tasks.get("T0").unwrap_or_else(|| panic!("no T0"));
        let dir = std::env::temp_dir().join(format!("shprd-169-clock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|err| panic!("{err}"));
        let file = dir.join("checks-clock");
        let status = || shprd_git::forge::PrStatus {
            approved: false,
            checks_passed: None,
            merged: false,
            head_sha: "abc123".to_string(),
            checks_detail: Default::default(),
        };
        let facts = |file: Option<&std::path::Path>| {
            let live = LiveFacts::new(
                Arc::new(Recording::default()),
                Arc::new(|_| BTreeSet::new()),
            );
            match file {
                Some(path) => live.with_clock_file(path.to_path_buf()),
                None => live,
            }
        };
        let first = facts(Some(&file));
        let stamped = first
            .pr_facts(task, &state, status(), 7, None)
            .checks_since_ms;
        assert!(stamped.is_some());
        drop(first);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let restarted = facts(Some(&file));
        let carried = restarted
            .pr_facts(task, &state, status(), 7, None)
            .checks_since_ms;
        let forgetful = facts(None)
            .pr_facts(task, &state, status(), 7, None)
            .checks_since_ms;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(carried, stamped, "the wait carried over the restart");
        assert!(forgetful > stamped, "with no file the wait starts again");
    }
}

#[cfg(test)]
mod check_finding_tests {
    use super::*;
    use shprd_core::event::GateStep;

    fn step(exit_code: Option<i32>, tail: &str) -> GateStep {
        GateStep {
            command: String::from("cargo test --workspace"),
            exit_code,
            duration_ms: 1,
            output_tail: tail.to_string(),
        }
    }

    #[test]
    fn a_timed_out_check_names_the_setting_that_sets_the_limit() {
        let tail = "Stopped: it ran past the time limit of 60 minutes and was killed, so the output below is cut where it was.\n\nrunning 9 tests";
        let detail = check_failure_detail(&step(None, tail), "main");
        assert!(detail.contains("tasks.check_timeout_mins"), "{detail}");
        assert!(detail.contains("60 minutes"), "{detail}");
        assert!(detail.contains("running 9 tests"), "{detail}");
    }

    #[test]
    fn a_failing_test_finding_keeps_its_block_and_names_no_setting() {
        let tail = "It exited with status 101.\n\n---- a_bad stdout ----\npanicked at x";
        let detail = check_failure_detail(&step(Some(101), tail), "main");
        assert!(detail.contains("---- a_bad stdout ----"), "{detail}");
        assert!(!detail.contains("check_timeout_mins"), "{detail}");
    }

    #[test]
    fn the_limit_is_in_minutes_and_zero_means_none() {
        assert_eq!(check_timeout_limit(60), Duration::from_secs(3600));
        assert!(check_timeout_limit(0) > Duration::from_secs(10 * 365 * 24 * 3600));
        assert_eq!(shprd_core::settings::DEFAULT_CHECK_TIMEOUT_MINS, 60);
    }

    /// The clash message keeps "do not rebase" and its reason, points the
    /// worker back to its brief for the hand-in, and does not hard-code a
    /// `--check` hand-in or shout.
    #[test]
    fn the_clash_message_defers_to_the_brief() {
        let brief = shprd_git::land::ClashBrief {
            base_ref: "main".to_string(),
            files: vec!["a.rs".to_string()],
            landed: vec!["abc1234 other work".to_string()],
        };
        let message = clash_message("T1", 2, &brief);
        assert!(message.contains("do not rebase"), "{message}");
        assert!(message.contains("Rebasing would rewrite"), "{message}");
        assert!(message.contains("as your brief says"), "{message}");
        assert!(!message.contains("--check"), "{message}");
        assert!(!message.contains("ONLY"), "{message}");
    }
}
