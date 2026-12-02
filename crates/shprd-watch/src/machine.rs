//! Pure watchdog state machine: signals in, actions out.
//!
//! Nothing here reads a clock or touches the filesystem; callers pass
//! [`Inputs`] with `now_ms` already filled in, which keeps the decision logic
//! deterministic and testable with plain numbers.
//!
//! Silence is only half the availability story. A worker parked at its own
//! prompt moves nothing, so a screen that never changes reads as healthy work
//! for ever. The other half is [`IDLE_REPORT_FACTOR`]: an agent that sits
//! [`AgentState::Idle`] (or [`AgentState::Done`]) for that many times the
//! policy's [`Policy::suspect_after_ms`] without reporting or recording a gate
//! result is escalated, because no news for that long is not work.

use crate::records::{ErrorKind, RecordError};
use crate::screen::ScreenSignal;
use crate::serve::Status;
use shprd_mux::AgentState;

/// Backoff used when a [`Policy`] supplies an empty backoff list.
const FALLBACK_BACKOFF_MS: u64 = 900_000;

/// How many times [`Policy::suspect_after_ms`] an agent may sit idle without
/// reporting before the watchdog escalates.
///
/// A stopped agent is legitimate for a while: it may be reading, running a
/// tool, or waiting for a brief. But a worker that reports nothing and whose
/// pane says it stopped is only visible here, so the ceiling is deliberately
/// short - two suspect windows - and the escalation names the fact ("idle, no
/// report") rather than guessing at a quota.
pub const IDLE_REPORT_FACTOR: u64 = 2;

/// The longest an agent may sit idle without reporting, in milliseconds.
fn idle_limit_ms(p: &Policy) -> u64 {
    p.suspect_after_ms.saturating_mul(IDLE_REPORT_FACTOR)
}

/// The reason an attempt that sat idle without reporting is escalated with.
///
/// It names what was seen - an idle agent, and no report - and never a guess at
/// why, so a human reading the log can tell this apart from a quota or a crash.
pub const IDLE_ESCALATION_REASON: &str = "idle, no report";

/// The reason an agent the host cannot place, whose screen and record both
/// stopped moving, is escalated with.
///
/// Silence is not a verdict about the program: a quiet build, a long test run
/// or a prompt nobody answered all look the same. So it asks a person, and
/// never marks anything dry.
pub const SILENCE_ESCALATION_REASON: &str = "no output for too long";

/// Why a worker's process ending hands its attempt on.
///
/// The one spelling of the reason a `HandedOff` event carries, so the exit
/// streak can be counted back out of the log by a watchdog that restarted.
pub const EXIT_REASON: &str = "agent process exited";

/// The tail every exit-budget escalation ends with.
const EXIT_ESCALATION_TAIL: &str = "times in a row on this attempt: pick up by hand";

/// The opening marker an exit-budget escalation carries.
///
/// A parking escalation is the only kind a later event lifts, so the watcher
/// that reads the log and the watchdog that writes it have to agree on which
/// escalations park: they share this marker instead of re-deriving it from
/// prose.
pub const PARK_EXIT_BUDGET: &str = "watch parked, exit budget spent";

/// The opening marker a failed hand-off's escalation carries.
pub const PARK_HANDOFF_FAILED: &str = "watch parked, hand-off failed";

/// Which escalation parked a task's watch.
///
/// Nothing else parks: an escalation about a dry agent asks a human to act and
/// keeps standing until they do, while these two are lifted as soon as the log
/// holds a newer spawn or hand-off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParkReason {
    /// The attempt spent its exit budget.
    ExitBudget,
    /// A hand-off could not be made, so the attempt cannot go on by itself.
    HandoffFailed,
}

impl ParkReason {
    /// The marker this parking opens its escalation body with.
    pub fn marker(self) -> &'static str {
        match self {
            Self::ExitBudget => PARK_EXIT_BUDGET,
            Self::HandoffFailed => PARK_HANDOFF_FAILED,
        }
    }

    /// What the watch shows as this parking's reason.
    ///
    /// It opens with the marker, so a watcher rebuilding its memory from the log
    /// still reads it as a parking and can lift it.
    pub fn reason(self) -> &'static str {
        match self {
            Self::ExitBudget => "watch parked, exit budget spent: pick the task up by hand",
            Self::HandoffFailed => "watch parked, hand-off failed: a human's now",
        }
    }

    /// The parking `body` records, if it records one.
    pub fn of_body(body: &str) -> Option<Self> {
        [Self::ExitBudget, Self::HandoffFailed]
            .into_iter()
            .find(|parking| body.contains(parking.marker()))
    }
}

/// The reason an attempt whose exit budget is spent is escalated with.
fn exit_escalation_reason(exits: usize) -> String {
    format!(
        "{}: {EXIT_REASON} {exits} {EXIT_ESCALATION_TAIL}",
        ParkReason::ExitBudget.marker()
    )
}

/// Where a dry verdict came from.
///
/// A worker's process exiting is deliberately not one of these: the agent may
/// be perfectly usable, so an exit hands the attempt on instead of drying
/// anything. Neither is silence: it escalates
/// ([`SILENCE_ESCALATION_REASON`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A provider error record in the session's transcript.
    Record,
    /// The serve instance keeps retrying a failed turn.
    Serve,
    /// The pane's screen matched a configured dry pattern.
    Screen,
}

/// What the watchdog currently believes about one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// Output is moving; nothing to do.
    Working,
    /// The screen has not moved for a while, but not long enough to act.
    Suspect {
        /// When the suspicion started, in epoch milliseconds.
        since_ms: u64,
    },
    /// The agent is not usable and a hand-off is warranted.
    Dry {
        /// When the dry verdict was reached, in epoch milliseconds.
        since_ms: u64,
        /// Human-readable explanation, shown to the operator.
        reason: String,
        /// When the next canary probe is due, in epoch milliseconds.
        retry_at_ms: u64,
        /// Which signal produced this verdict.
        source: Source,
        /// Whether the one probe for this attempt was already sent.
        canary_sent: bool,
    },
    /// A canary succeeded: the agent is believed usable again.
    Available,
    /// The worker keeps dying: only a human can decide what to do next.
    Escalated {
        /// When the escalation was reached, in epoch milliseconds.
        since_ms: u64,
        /// Human-readable explanation, shown to the operator.
        reason: String,
    },
}

/// Something the caller must do as a result of [`Watch::step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Mark the session dry in persisted state.
    MarkDry {
        /// Why the session went dry, for the operator.
        reason: String,
        /// When the agent is expected back, in epoch milliseconds: the
        /// provider's reset time when it gave one, and otherwise the policy's
        /// backoff end, so no dry mark ever lasts forever.
        reset_at_ms: Option<u64>,
    },
    /// Hand the attempt to a worker.
    HandOff {
        /// Why the attempt is being handed over, for the record.
        reason: String,
        /// True when the hand-off follows a dry verdict, so the outgoing agent
        /// stays on cooldown. False when only the attempt's worker is gone and
        /// the agent itself is still usable.
        dry: bool,
    },
    /// Stop handing off and ask a human: the worker keeps dying.
    Escalate {
        /// What the human is being asked about.
        reason: String,
    },
    /// Probe the dry agent with a cheap request to see whether it recovered.
    Canary,
    /// Clear the dry mark: the agent is usable again.
    MarkAvailable,
}

/// Every signal the watchdog sees at one polling instant.
#[derive(Debug, Clone, PartialEq)]
pub struct Inputs {
    /// The current time, in epoch milliseconds.
    pub now_ms: u64,
    /// The newest provider error in the record, if any.
    pub record_error: Option<RecordError>,
    /// The serve instance's view of the session, if it reports one.
    pub serve: Option<Status>,
    /// The pane's screen signal, if the pane could be read.
    pub screen: Option<ScreenSignal>,
    /// Whether the agent's process has ended.
    pub process_exited: bool,
    /// The newest activity the agent's own record shows, in epoch
    /// milliseconds, when the caller could read one.
    ///
    /// A record that moves is an agent at work even when its screen is still
    /// (a static TUI over a long tool call), so it counts as liveness. The same
    /// rule as [`Inputs::report_or_gate_ms`]: leave out a time this clock
    /// cannot compare with `now_ms`.
    pub record_activity_ms: Option<u64>,
    /// When this attempt last reported or recorded a gate result, in epoch
    /// milliseconds, if it ever did.
    ///
    /// The idle ceiling is about *no news*, so a report or a gate result after
    /// the pane stopped is news: it restarts the clock. A caller must leave out
    /// a timestamp it cannot compare with `now_ms`; two clocks that disagree
    /// prove nothing.
    pub report_or_gate_ms: Option<u64>,
}

/// Thresholds and backoff schedules for the watchdog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// How long the screen may sit unchanged before the agent is suspect.
    pub suspect_after_ms: u64,
    /// How long an agent may stay suspect before it is declared dry.
    pub dry_after_suspect_ms: u64,
    /// Backoff for each tolerated serve retry, before going dry.
    pub transient_backoff_ms: Vec<u64>,
    /// Backoff for successive dry attempts, indexed by dry count.
    pub dry_backoff_ms: Vec<u64>,
    /// How many of one attempt's workers may exit in a row before the watchdog
    /// stops handing off and asks a human instead.
    ///
    /// A crashed worker is replaced silently, because a fresh process usually
    /// runs: a worker that dies this many times running the same brief is not
    /// going to be fixed by a fourth one.
    pub exit_budget: usize,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            suspect_after_ms: 180_000,
            dry_after_suspect_ms: 120_000,
            transient_backoff_ms: vec![60_000, 120_000, 240_000, 480_000],
            dry_backoff_ms: vec![900_000, 1_800_000, 3_600_000],
            exit_budget: 3,
        }
    }
}

/// How long one continuous run of serve retries is tolerated: the whole
/// [`Policy::transient_backoff_ms`] schedule added up, or the fallback when the
/// policy lists no steps.
fn transient_budget(p: &Policy) -> u64 {
    p.transient_backoff_ms
        .iter()
        .copied()
        .reduce(u64::saturating_add)
        .unwrap_or(FALLBACK_BACKOFF_MS)
}

/// Carries the watchdog's memory from one [`Watch::step`] to the next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    /// What the watchdog believes right now; also exposed to readers.
    pub health: Health,
    /// When the current run of serve retries was first seen, if it is running.
    ///
    /// `None` means no retry is outstanding: the next retry observation starts
    /// a fresh budget.
    transient_since_ms: Option<u64>,
    /// How many times the agent has gone dry in this run of trouble.
    dry_count: usize,
    /// How many of this attempt's workers have exited in a row.
    ///
    /// A hand-off keeps the attempt, so the count survives it: that is what
    /// makes a worker that dies every time escalate instead of being replaced
    /// for ever.
    exit_count: usize,
    /// When the agent was first seen stopped without having reported since, in
    /// epoch milliseconds.
    ///
    /// `None` while it is not stopped. A report or a gate result after this
    /// moment moves it forward ([`Inputs::report_or_gate_ms`]), so the ceiling
    /// is measured from the newest thing the attempt said.
    idle_since_ms: Option<u64>,
}

impl Default for Watch {
    fn default() -> Self {
        Self::new()
    }
}

impl Watch {
    /// A watchdog that has seen nothing yet.
    pub fn new() -> Self {
        Self {
            health: Health::Working,
            transient_since_ms: None,
            dry_count: 0,
            exit_count: 0,
            idle_since_ms: None,
        }
    }

    /// The next dry backoff, consuming one entry of the schedule.
    fn next_dry_backoff(&mut self, p: &Policy) -> u64 {
        let last = p.dry_backoff_ms.len().saturating_sub(1);
        let step = p
            .dry_backoff_ms
            .get(self.dry_count.min(last))
            .copied()
            .unwrap_or(FALLBACK_BACKOFF_MS);
        self.dry_count = self.dry_count.saturating_add(1);
        step
    }

    /// Move into [`Health::Dry`] and report the actions that implies.
    fn go_dry(
        &mut self,
        now_ms: u64,
        source: Source,
        reason: String,
        reset_at_ms: Option<u64>,
        p: &Policy,
    ) -> Vec<Action> {
        let backoff = self.next_dry_backoff(p);
        // A dry mark with no end is dry for ever, and a roster of one has no
        // other worker to fall back on: the policy's cooldown stands in for a
        // reset the provider never gave, so the canary can re-admit the agent.
        let backoff_end = now_ms.saturating_add(backoff);
        let retry_at_ms = reset_at_ms.unwrap_or(backoff_end);
        self.transient_since_ms = None;
        self.idle_since_ms = None;
        self.health = Health::Dry {
            since_ms: now_ms,
            reason: reason.clone(),
            retry_at_ms,
            source,
            canary_sent: false,
        };
        vec![
            Action::MarkDry {
                reason: reason.clone(),
                reset_at_ms: Some(retry_at_ms),
            },
            Action::HandOff { reason, dry: true },
        ]
    }

    /// A worker process is gone: hand the attempt on, dry nothing.
    ///
    /// The program was never at fault, so nothing about it is recorded as
    /// unusable, and the hand-off may well pick the same agent again: a fresh
    /// process is a perfectly good replacement. Only a worker that keeps dying
    /// on the same attempt is a decision for a human.
    fn on_exit(&mut self, now_ms: u64, p: &Policy) -> Vec<Action> {
        self.exit_count = self.exit_count.saturating_add(1);
        self.transient_since_ms = None;
        self.idle_since_ms = None;
        let reason = String::from(EXIT_REASON);
        if self.exit_count > p.exit_budget.max(1) {
            // The same words `resume` rebuilds from the log, so a human's
            // hand-off lifts this parking even when no tick saw it parked.
            self.health = Health::Escalated {
                since_ms: now_ms,
                reason: String::from(ParkReason::ExitBudget.reason()),
            };
            return vec![Action::Escalate {
                reason: exit_escalation_reason(self.exit_count),
            }];
        }
        self.health = Health::Working;
        vec![Action::HandOff { reason, dry: false }]
    }

    /// Rebuilds what this watch remembers from what the log already says.
    ///
    /// A restarted watchdog starts with no memory, so the exit streak is handed
    /// in from the log rather than counted from zero: a crash loop must not
    /// survive the watchdog's own restart.
    ///
    /// The log is the one authority on parking too. The watcher decides it with
    /// one rule and hands the verdict in on every tick, so a parking the log
    /// still holds is applied - nothing is handed off or escalated twice for
    /// it - and a parking the log has moved past is lifted, whether the log
    /// moved on by a new attempt, a fresh worker or a retried hand-off.
    pub fn resume(&mut self, exits: usize, parked: Option<(u64, ParkReason)>) {
        self.exit_count = exits;
        if let Some((since_ms, why)) = parked {
            self.health = Health::Escalated {
                since_ms,
                reason: String::from(why.reason()),
            };
            self.transient_since_ms = None;
        } else if self.is_parked() {
            // The log moved past the parking, so the attempt is watched again on
            // whichever worker the log now names.
            self.health = Health::Working;
            self.transient_since_ms = None;
        }
    }

    /// Whether this watch is showing a parking escalation.
    ///
    /// Only a parking is lifted by the log moving on; any other escalation is a
    /// human's to answer and keeps standing.
    fn is_parked(&self) -> bool {
        matches!(
            &self.health,
            Health::Escalated { reason, .. } if ParkReason::of_body(reason).is_some()
        )
    }

    /// The attempt was handed on: a new worker continues it.
    ///
    /// The fresh process has proved nothing yet, so health starts over, but the
    /// count of exits stays: a worker that dies again on the same attempt is
    /// the next entry in the same streak.
    pub fn after_handoff(&mut self) {
        self.health = Health::Working;
        self.transient_since_ms = None;
        self.idle_since_ms = None;
    }

    /// Fold one polling instant into the health verdict.
    ///
    /// Rules run in priority order: an exited worker, an unretryable provider
    /// error, serve retries, a dry screen pattern, an agent that stopped and
    /// said nothing for too long, then silence. An exit hands the attempt on
    /// without drying anything; every other verdict dries the agent except the
    /// idle ceiling, which escalates: a stopped agent proves nothing about its
    /// program, so nothing is marked dry on its account. While already dry only an exit and
    /// the canary is considered, and while escalated nothing is.
    ///
    /// The screen pattern is the fallback, not a peer of the others: a harness
    /// whose record or serve instance reports something is judged by that, and
    /// the screen decides only for a stopped agent, from the bottom lines of
    /// its pane. Anything else lets a file the agent reads dry its program.
    pub fn step(&mut self, i: &Inputs, p: &Policy) -> Vec<Action> {
        // A worker that exited is handed on even while its program is dry: the
        // exit is checked before the canary wait, or a dead worker would sit
        // there until the retry time.
        if matches!(self.health, Health::Dry { .. }) && i.process_exited {
            return self.on_exit(i.now_ms, p);
        }
        if let Health::Dry {
            retry_at_ms,
            canary_sent,
            ..
        } = &mut self.health
        {
            if *canary_sent || i.now_ms < *retry_at_ms {
                return Vec::new();
            }
            *canary_sent = true;
            return vec![Action::Canary];
        }

        if let Health::Escalated { since_ms, reason } = &self.health {
            // An escalation for silence or for an idle agent is lifted by the
            // attempt itself speaking again: a report or a gate result, a record
            // that moved, or (for silence) a screen that moved. Anything else -
            // a parking, a worker that keeps dying - is a human's now.
            let since_ms = *since_ms;
            let quiet = reason == IDLE_ESCALATION_REASON || reason == SILENCE_ESCALATION_REASON;
            let spoke = i.report_or_gate_ms.is_some_and(|at| at > since_ms)
                || (reason == SILENCE_ESCALATION_REASON
                    && (i.record_activity_ms.is_some_and(|at| at > since_ms)
                        || i.screen
                            .as_ref()
                            .is_some_and(|screen| screen.liveness.changed)));
            if !(quiet && spoke) {
                return Vec::new();
            }
            self.health = Health::Working;
            self.idle_since_ms = None;
        }

        if i.process_exited {
            return self.on_exit(i.now_ms, p);
        }

        if let Some(err) = &i.record_error
            && is_unretryable(err.kind)
        {
            let reason = err.message.clone();
            return self.go_dry(i.now_ms, Source::Record, reason, err.resets_at_ms, p);
        }

        if let Some(status) = &i.serve {
            if let Status::Retry { message, .. } = status {
                // The run of retries is timed, not counted: one retry that the
                // server keeps re-issuing must not age into a dry verdict, so
                // the clock starts with the first observation and only the
                // whole backoff schedule expiring is fatal.
                let since_ms = *self.transient_since_ms.get_or_insert(i.now_ms);
                if i.now_ms.saturating_sub(since_ms) > transient_budget(p) {
                    let reason = message.clone();
                    return self.go_dry(i.now_ms, Source::Serve, reason, None, p);
                }
            } else {
                // Any other serve status ends the run of retries.
                self.transient_since_ms = None;
            }
        }

        let Some(screen) = &i.screen else {
            return Vec::new();
        };

        // A harness that reports its own errors is judged by them. The record
        // and the serve instance were read and said nothing fatal, so words on
        // the screen must not overrule them: the agent is often printing a
        // file, a diff or a tool's output, and any of those may quote "quota".
        let structured = i.record_error.is_some() || i.serve.is_some();
        // And a screen pattern needs an agent that stopped. A CLI that runs out
        // of quota stops at its own prompt with the message on screen; an agent
        // still working, waiting on a human, or one the host cannot place
        // (`Unknown`) proves nothing about its program from the text it shows.
        let stopped = matches!(screen.agent_state, AgentState::Idle | AgentState::Done);
        if let Some(pattern) = &screen.dry_pattern
            && !structured
            && stopped
        {
            let reason = pattern.clone();
            return self.go_dry(i.now_ms, Source::Screen, reason, None, p);
        }

        if matches!(screen.agent_state, AgentState::Idle | AgentState::Done) {
            self.transient_since_ms = None;
            // A stopped agent is not suspect - it may be waiting on a brief, a
            // tool or a human. It is also not proof of work: a pane that never
            // moves and a record that never reports look the same for ever, so
            // the attempt is escalated once the idle ceiling passes.
            let since = *self.idle_since_ms.get_or_insert(i.now_ms);
            // A report or a gate result after the pane stopped is the attempt
            // saying something, so the ceiling is measured from the newest of
            // them rather than from when the screen stopped moving.
            let since = match i.report_or_gate_ms {
                Some(spoke_at) if spoke_at > since => spoke_at,
                _ => since,
            };
            self.idle_since_ms = Some(since);
            if i.now_ms.saturating_sub(since) > idle_limit_ms(p) {
                let reason = String::from(IDLE_ESCALATION_REASON);
                self.health = Health::Escalated {
                    since_ms: i.now_ms,
                    reason: reason.clone(),
                };
                return vec![Action::Escalate { reason }];
            }
            self.health = Health::Working;
            return Vec::new();
        }

        // Anything else is a moving agent (or one the host cannot place), so
        // the idle clock stops.
        self.idle_since_ms = None;

        // A moving screen means the agent is producing again, so the retry
        // budget restarts.
        if screen.liveness.changed {
            self.transient_since_ms = None;
        }

        // The host says the agent is at work or waiting on a prompt: a static
        // screen over a long build, a test run or a permission prompt is not
        // silence, and nothing is decided from it.
        if matches!(
            screen.agent_state,
            AgentState::Working | AgentState::Blocked
        ) {
            self.health = Health::Working;
            return Vec::new();
        }

        // Only an agent the host cannot place is judged by silence, and a
        // record that moved after the screen last did is the agent at work.
        let screen_still_since = i.now_ms.saturating_sub(screen.liveness.unchanged_for_ms);
        let record_moved = i
            .record_activity_ms
            .is_some_and(|at| at > screen_still_since && at <= i.now_ms);
        let moving = screen.liveness.changed || record_moved;

        let suspect_since = match &self.health {
            Health::Suspect { since_ms } => Some(*since_ms),
            _ => None,
        };

        if let Some(since_ms) = suspect_since {
            if moving {
                self.health = Health::Working;
            } else if i.now_ms.saturating_sub(since_ms) >= p.dry_after_suspect_ms {
                // Silence escalates: it says nothing about the program, so the
                // program is never marked dry and the task is not handed on.
                let reason = String::from(SILENCE_ESCALATION_REASON);
                self.health = Health::Escalated {
                    since_ms: i.now_ms,
                    reason: reason.clone(),
                };
                return vec![Action::Escalate { reason }];
            }
        } else if !moving && screen.liveness.unchanged_for_ms >= p.suspect_after_ms {
            self.health = Health::Suspect { since_ms: i.now_ms };
        }

        Vec::new()
    }

    /// Record the outcome of a canary probe.
    ///
    /// Success clears the dry mark and every counter; failure keeps the agent
    /// dry and schedules a later probe with the next backoff.
    pub fn canary_result(&mut self, ok: bool, now_ms: u64, p: &Policy) -> Vec<Action> {
        if ok {
            self.health = Health::Available;
            self.transient_since_ms = None;
            self.dry_count = 0;
            return vec![Action::MarkAvailable];
        }
        let backoff = self.next_dry_backoff(p);
        if let Health::Dry {
            retry_at_ms,
            canary_sent,
            ..
        } = &mut self.health
        {
            *retry_at_ms = now_ms.saturating_add(backoff);
            *canary_sent = false;
        }
        Vec::new()
    }
}

/// Whether an error is one the agent cannot retry past by itself.
///
/// A rate limit is not one: it passes by itself ([`ErrorKind::verdict`] calls
/// it passing), and the provider ladder nudges it at 1, 2, 4 and 8 minutes
/// before any handover. Drying the program on the first 429 would hand off
/// before the ladder's first nudge was due.
fn is_unretryable(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::Quota | ErrorKind::Auth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Liveness;

    /// A fixed epoch time so the timelines read as plain offsets.
    const NOW: u64 = 1_700_000_000_000;

    /// Inputs with every signal absent.
    fn inputs(now_ms: u64) -> Inputs {
        Inputs {
            now_ms,
            record_error: None,
            serve: None,
            screen: None,
            process_exited: false,
            record_activity_ms: None,
            report_or_gate_ms: None,
        }
    }

    /// A screen signal in `state` whose screen has been still for a while.
    fn still(state: AgentState, unchanged_for_ms: u64) -> ScreenSignal {
        ScreenSignal {
            dry_pattern: None,
            reset_hint: None,
            liveness: Liveness {
                changed: false,
                unchanged_for_ms,
            },
            agent_state: state,
        }
    }

    /// A pane the host cannot place that has produced nothing for
    /// `unchanged_for_ms`: the one state silence is judged in.
    fn silence(now_ms: u64, unchanged_for_ms: u64) -> Inputs {
        Inputs {
            screen: Some(still(AgentState::Unknown, unchanged_for_ms)),
            ..inputs(now_ms)
        }
    }

    #[test]
    fn silence_goes_suspect_then_escalates_and_never_dries() {
        let p = Policy::default();
        let mut w = Watch::new();

        assert_eq!(w.step(&silence(NOW, 179_999), &p), Vec::new());
        assert_eq!(w.health, Health::Working);

        let suspect_at = NOW + 180_000;
        assert_eq!(w.step(&silence(suspect_at, 180_000), &p), Vec::new());
        assert_eq!(
            w.health,
            Health::Suspect {
                since_ms: suspect_at
            }
        );

        assert_eq!(w.step(&silence(NOW + 270_000, 270_000), &p), Vec::new());
        let acts = w.step(&silence(NOW + 300_000, 300_000), &p);
        // A5: no dry mark and no hand-off, a person is asked.
        assert_eq!(
            acts,
            vec![Action::Escalate {
                reason: String::from(SILENCE_ESCALATION_REASON),
            }]
        );
        assert!(matches!(w.health, Health::Escalated { .. }));
        // The screen moving again lifts it (A29).
        let moved = Inputs {
            screen: Some(ScreenSignal {
                liveness: Liveness {
                    changed: true,
                    unchanged_for_ms: 0,
                },
                ..still(AgentState::Unknown, 0)
            }),
            ..inputs(NOW + 400_000)
        };
        assert_eq!(w.step(&moved, &p), Vec::new());
        assert_eq!(w.health, Health::Working);
    }

    #[test]
    fn a_working_or_blocked_agent_is_never_judged_by_silence() {
        // A5: `cargo test --workspace` behind a static screen, or a permission
        // prompt nobody answered yet.
        let p = Policy::default();
        for state in [AgentState::Working, AgentState::Blocked] {
            let mut w = Watch::new();
            for minutes in [3u64, 5, 10, 60] {
                let at = NOW + minutes * 60_000;
                let i = Inputs {
                    screen: Some(still(state, minutes * 60_000)),
                    ..inputs(at)
                };
                assert_eq!(w.step(&i, &p), Vec::new(), "{state:?} at {minutes} min");
                assert_eq!(w.health, Health::Working);
            }
        }
    }

    #[test]
    fn a_record_that_moved_is_liveness_behind_a_still_screen() {
        let p = Policy::default();
        let mut w = Watch::new();
        for minutes in [3u64, 5, 10] {
            let at = NOW + minutes * 60_000;
            let i = Inputs {
                // The screen has not moved for ten minutes, the record wrote a
                // minute ago.
                record_activity_ms: Some(at - 60_000),
                ..silence(at, 600_000)
            };
            assert_eq!(w.step(&i, &p), Vec::new());
            assert_eq!(w.health, Health::Working);
        }
    }

    #[test]
    fn a_rate_limit_in_the_record_does_not_dry_the_program() {
        // A6: one 429 passes by itself; the ladder nudges it first.
        let p = Policy::default();
        let mut w = Watch::new();
        let i = Inputs {
            record_error: Some(RecordError {
                kind: ErrorKind::RateLimit,
                message: String::from("429 Too Many Requests"),
                at_ms: Some(NOW),
                resets_at_ms: None,
            }),
            ..inputs(NOW)
        };
        assert_eq!(w.step(&i, &p), Vec::new());
        assert_eq!(w.health, Health::Working);
    }

    #[test]
    fn quota_record_error_goes_dry_immediately() {
        let p = Policy::default();
        let mut w = Watch::new();
        let resets = NOW + 3_600_000;
        let i = Inputs {
            record_error: Some(RecordError {
                kind: ErrorKind::Quota,
                message: String::from("credit balance is too low"),
                at_ms: Some(NOW),
                resets_at_ms: Some(resets),
            }),
            ..inputs(NOW)
        };

        assert_eq!(
            w.step(&i, &p),
            vec![
                Action::MarkDry {
                    reason: String::from("credit balance is too low"),
                    reset_at_ms: Some(resets),
                },
                Action::HandOff {
                    reason: String::from("credit balance is too low"),
                    dry: true,
                },
            ]
        );
        assert_eq!(
            w.health,
            Health::Dry {
                since_ms: NOW,
                reason: String::from("credit balance is too low"),
                retry_at_ms: resets,
                source: Source::Record,
                canary_sent: false,
            }
        );
    }

    /// One polling instant in which the server reports a self-retry.
    fn retrying(now_ms: u64) -> Inputs {
        Inputs {
            serve: Some(Status::Retry {
                attempt: 1,
                message: String::from("overloaded"),
                next_at_ms: None,
            }),
            ..inputs(now_ms)
        }
    }

    #[test]
    fn serve_retries_are_tolerated_for_the_whole_backoff_schedule() {
        let p = Policy::default();
        let mut w = Watch::new();

        // A retry every 10 s for 10 minutes: one continuous retry well inside
        // the policy's 15 minute budget, so the agent is never declared dry.
        for tick in 0..=60 {
            assert_eq!(w.step(&retrying(NOW + tick * 10_000), &p), Vec::new());
            assert_eq!(w.health, Health::Working);
        }
    }

    #[test]
    fn serve_retries_go_dry_past_the_backoff_sum() {
        let p = Policy::default();
        let mut w = Watch::new();

        let mut dry_acts = None;
        for tick in 0..=96 {
            let acts = w.step(&retrying(NOW + tick * 10_000), &p);
            if !acts.is_empty() {
                dry_acts.get_or_insert(acts);
            }
        }

        let Some(acts) = dry_acts else {
            panic!("the retry budget expiring must be a dry verdict");
        };
        assert!(
            matches!(
                acts.as_slice(),
                [
                    Action::MarkDry {
                        reason,
                        reset_at_ms: Some(_),
                    },
                    Action::HandOff { dry: true, .. },
                ] if reason == "overloaded"
            ),
            "serve retries past the budget still dry the agent: {acts:?}"
        );
        assert!(matches!(
            w.health,
            Health::Dry {
                source: Source::Serve,
                ..
            }
        ));
    }

    /// The budget is a threshold to exceed, not to reach: a retry still being
    /// reported at exactly one budget's worth of elapsed time is inside the
    /// schedule, and only the first instant past it is fatal.
    #[test]
    fn serve_retries_dry_only_past_the_backoff_sum() {
        let p = Policy::default();
        let budget = transient_budget(&p);
        assert_eq!(budget, 900_000, "the default schedule sums to 15 minutes");
        let mut w = Watch::new();

        // The clock starts with the first observation.
        assert_eq!(w.step(&retrying(NOW), &p), Vec::new());
        assert_eq!(w.health, Health::Working);

        // Exactly one budget later the retry spell is not yet fatal.
        assert_eq!(w.step(&retrying(NOW + budget), &p), Vec::new());
        assert_eq!(w.health, Health::Working);

        // One millisecond past it is.
        let dry_at = NOW + budget + 1;
        assert_eq!(
            w.step(&retrying(dry_at), &p),
            vec![
                Action::MarkDry {
                    reason: String::from("overloaded"),
                    reset_at_ms: Some(dry_at + 900_000),
                },
                Action::HandOff {
                    reason: String::from("overloaded"),
                    dry: true,
                },
            ]
        );
        assert_eq!(
            w.health,
            Health::Dry {
                since_ms: dry_at,
                reason: String::from("overloaded"),
                retry_at_ms: dry_at + 900_000,
                source: Source::Serve,
                canary_sent: false,
            }
        );
    }

    #[test]
    fn a_non_retry_status_restarts_the_transient_clock() {
        let p = Policy::default();
        let mut w = Watch::new();

        for tick in 0..=60 {
            assert_eq!(w.step(&retrying(NOW + tick * 10_000), &p), Vec::new());
        }

        // The server reports idle: the retry spell is over.
        let idle = Inputs {
            serve: Some(Status::Idle),
            ..inputs(NOW + 610_000)
        };
        assert_eq!(w.step(&idle, &p), Vec::new());
        assert_eq!(w.health, Health::Working);

        // A further 10 minutes of retries stays inside the budget because the
        // clock restarted with the first retry after the idle report.
        for tick in 1..=60 {
            let acts = w.step(&retrying(NOW + 610_000 + tick * 10_000), &p);
            assert_eq!(acts, Vec::new());
            assert_eq!(w.health, Health::Working);
        }
    }

    #[test]
    fn a_screen_change_clears_suspicion() {
        let p = Policy::default();
        let mut w = Watch::new();
        w.step(&silence(NOW, 180_000), &p);
        assert!(matches!(w.health, Health::Suspect { .. }));

        let moved = Inputs {
            screen: Some(ScreenSignal {
                liveness: Liveness {
                    changed: true,
                    unchanged_for_ms: 0,
                },
                ..still(AgentState::Working, 0)
            }),
            ..inputs(NOW + 200_000)
        };
        assert_eq!(w.step(&moved, &p), Vec::new());
        assert_eq!(w.health, Health::Working);
    }

    /// One polling instant of a pane the host calls idle, with the attempt's
    /// last report or gate result (if any) given.
    fn idling(now_ms: u64, report_or_gate_ms: Option<u64>) -> Inputs {
        Inputs {
            screen: Some(still(AgentState::Idle, 10_000_000)),
            report_or_gate_ms,
            ..inputs(now_ms)
        }
    }

    /// An idle agent is not suspect: a stopped pane moves nothing, so the
    /// silence rule can never see it. It is also not work: past the idle
    /// ceiling the attempt is escalated, and the reason says what was seen.
    #[test]
    fn an_idle_agent_that_never_reports_is_escalated() {
        let p = Policy::default();
        let mut w = Watch::new();
        let limit = idle_limit_ms(&p);
        assert_eq!(limit, 360_000, "two suspect windows by default");

        // The clock starts with the first instant the pane is seen stopped.
        assert_eq!(w.step(&idling(NOW, None), &p), Vec::new());
        assert_eq!(w.health, Health::Working);

        // Exactly one ceiling later it is still inside the window.
        assert_eq!(w.step(&idling(NOW + limit, None), &p), Vec::new());
        assert_eq!(w.health, Health::Working);

        // One millisecond past it is an escalation, not a dry mark: an idle
        // agent proves nothing about its program.
        let escalated_at = NOW + limit + 1;
        assert_eq!(
            w.step(&idling(escalated_at, None), &p),
            vec![Action::Escalate {
                reason: String::from("idle, no report"),
            }]
        );
        assert_eq!(
            w.health,
            Health::Escalated {
                since_ms: escalated_at,
                reason: String::from("idle, no report"),
            }
        );

        // One escalation, not one per tick.
        assert_eq!(w.step(&idling(escalated_at + 1_000, None), &p), Vec::new());

        // A29: the worker reports after all, and the escalation is lifted by
        // the attempt itself, not left for a person.
        let reported = escalated_at + 2_000;
        assert_eq!(
            w.step(&idling(reported + 1, Some(reported)), &p),
            Vec::new()
        );
        assert_eq!(w.health, Health::Working);
    }

    /// A report or a gate result after the pane stopped is the attempt saying
    /// something, so the ceiling is measured from it, not from the pause.
    #[test]
    fn a_report_after_the_pane_stopped_restarts_the_idle_clock() {
        let p = Policy::default();
        let limit = idle_limit_ms(&p);
        let mut w = Watch::new();

        assert_eq!(w.step(&idling(NOW, None), &p), Vec::new());
        // It reported while idle: the clock starts from the report.
        let reported_at = NOW + 100_000;
        assert_eq!(
            w.step(&idling(reported_at, Some(reported_at)), &p),
            Vec::new()
        );
        assert_eq!(
            w.step(&idling(reported_at + limit, Some(reported_at)), &p),
            Vec::new(),
            "a report inside the window keeps the attempt out of the escalation"
        );
        assert!(matches!(
            w.step(&idling(reported_at + limit + 1, Some(reported_at)), &p).as_slice(),
            [Action::Escalate { reason }] if reason == "idle, no report"
        ));
    }

    /// An agent that starts moving again is working, whatever its pause was.
    #[test]
    fn a_moving_agent_clears_the_idle_clock() {
        let p = Policy::default();
        let limit = idle_limit_ms(&p);
        let mut w = Watch::new();

        assert_eq!(w.step(&idling(NOW, None), &p), Vec::new());
        let moving = Inputs {
            screen: Some(ScreenSignal {
                liveness: Liveness {
                    changed: true,
                    unchanged_for_ms: 0,
                },
                ..still(AgentState::Working, 0)
            }),
            ..inputs(NOW + 10_000)
        };
        assert_eq!(w.step(&moving, &p), Vec::new());

        // Stopped again: the ceiling starts over.
        assert_eq!(w.step(&idling(NOW + 20_000, None), &p), Vec::new());
        assert_eq!(w.step(&idling(NOW + 20_000 + limit, None), &p), Vec::new());
        assert!(matches!(w.health, Health::Working));
    }

    /// One polling instant in which the attempt's worker is gone.
    fn exited(now_ms: u64) -> Inputs {
        Inputs {
            process_exited: true,
            ..inputs(now_ms)
        }
    }

    /// A screen whose dry pattern matches: a real "this agent is unusable"
    /// signal, and one the provider gives no reset time for. The CLI hit its
    /// limit, so it stopped at its own prompt and printed the message there.
    fn dry_screen(now_ms: u64) -> Inputs {
        Inputs {
            screen: Some(ScreenSignal {
                dry_pattern: Some(String::from("usage limit reached")),
                ..still(AgentState::Idle, 0)
            }),
            ..inputs(now_ms)
        }
    }

    /// An exited process is a lost worker, not an unusable program: the task is
    /// handed on and nothing is marked dry, so the roster stays usable.
    #[test]
    fn an_exited_process_hands_off_without_drying_the_agent() {
        let p = Policy::default();
        let mut w = Watch::new();

        assert_eq!(
            w.step(&exited(NOW), &p),
            vec![Action::HandOff {
                reason: String::from("agent process exited"),
                dry: false,
            }]
        );
        assert_eq!(w.health, Health::Working);
    }

    /// A worker that keeps dying on one attempt is not a hand-off problem: the
    /// policy's budget runs out and a human is asked, instead of a fourth
    /// replacement that would only die the same way.
    #[test]
    fn exits_past_the_budget_escalate_instead_of_handing_off_again() {
        let p = Policy::default();
        assert_eq!(p.exit_budget, 3);
        let mut w = Watch::new();

        for round in 0..p.exit_budget {
            assert_eq!(
                w.step(&exited(NOW + round as u64 * 1_000), &p),
                vec![Action::HandOff {
                    reason: String::from("agent process exited"),
                    dry: false,
                }],
                "exit {} is still replaced silently",
                round + 1
            );
            // The hand-off starts a fresh worker, which proves nothing yet.
            w.after_handoff();
        }

        let escalated_at = NOW + 3_000;
        let acts = w.step(&exited(escalated_at), &p);
        assert_eq!(acts.len(), 1);
        assert!(
            matches!(
                acts.as_slice(),
                [Action::Escalate { reason }]
                    if reason.contains("4 times in a row") && !reason.is_empty()
            ),
            "the fourth exit escalates: {acts:?}"
        );
        assert!(matches!(
            w.health,
            Health::Escalated {
                since_ms,
                ..
            } if since_ms == escalated_at
        ));

        // One escalation, not one per tick.
        assert_eq!(w.step(&exited(escalated_at + 1_000), &p), Vec::new());
    }

    /// A hand-off to another agent keeps the streak: the same attempt losing
    /// worker after worker escalates no matter which agent ran it.
    #[test]
    fn a_hand_off_to_another_agent_keeps_the_exit_streak() {
        let p = Policy::default();
        let mut w = Watch::new();
        for round in 0..p.exit_budget {
            w.step(&exited(NOW + round as u64 * 1_000), &p);
            w.after_handoff();
        }
        assert!(matches!(
            w.step(&exited(NOW + 3_000), &p).as_slice(),
            [Action::Escalate { .. }]
        ));
    }

    /// A parking belongs to the log, not to this process: once the log records
    /// a later worker, a watchdog that kept running stops waiting for a human.
    #[test]
    fn a_parked_watch_unparks_when_the_log_moves_past_the_escalation() {
        let p = Policy::default();
        let mut w = Watch::new();
        for round in 0..=p.exit_budget {
            let acts = w.step(&exited(NOW + round as u64 * 1_000), &p);
            if matches!(acts.as_slice(), [Action::HandOff { .. }]) {
                w.after_handoff();
            }
        }
        assert!(matches!(w.health, Health::Escalated { .. }));

        // The log still holds the escalation: a human was asked, so nothing is
        // decided here twice.
        w.resume(w.exit_count, Some((NOW, ParkReason::ExitBudget)));
        assert!(matches!(w.health, Health::Escalated { .. }));
        assert_eq!(w.step(&exited(NOW + 4_000), &p), Vec::new());

        // A worker started since then, so the attempt is monitored again and
        // the streak is whatever the log now counts for it.
        w.resume(0, None);
        assert_eq!(w.health, Health::Working);
        assert_eq!(
            w.step(&exited(NOW + 5_000), &p),
            vec![Action::HandOff {
                reason: String::from(EXIT_REASON),
                dry: false,
            }]
        );
    }

    /// Every parking is the log's, so the same "the log moved on" lifts a
    /// failed hand-off too: without that, a human's retry is never watched.
    #[test]
    fn a_parking_the_log_drops_is_lifted() {
        let p = Policy::default();
        let mut w = Watch::new();
        w.resume(0, Some((NOW, ParkReason::HandoffFailed)));
        assert!(matches!(w.health, Health::Escalated { .. }));

        w.resume(0, None);
        assert_eq!(w.health, Health::Working);
        assert_eq!(w.step(&exited(NOW + 1_000), &p).len(), 1);
    }

    /// Drive `w` into a dry verdict through a screen pattern.
    fn go_dry(w: &mut Watch, p: &Policy) {
        w.step(&dry_screen(NOW), p);
    }

    #[test]
    fn a_worker_that_exits_while_dry_is_handed_on() {
        let p = Policy::default();
        let mut w = Watch::new();
        go_dry(&mut w, &p);
        let mut exited = inputs(NOW + 1_000);
        exited.process_exited = true;
        assert!(matches!(
            w.step(&exited, &p).as_slice(),
            [Action::HandOff { dry: false, .. }]
        ));
    }

    #[test]
    fn canary_success_marks_available() {
        let p = Policy::default();
        let mut w = Watch::new();
        go_dry(&mut w, &p);

        assert_eq!(w.step(&inputs(NOW + 899_999), &p), Vec::new());
        assert_eq!(w.step(&inputs(NOW + 900_000), &p), vec![Action::Canary]);
        assert_eq!(w.step(&inputs(NOW + 900_001), &p), Vec::new());

        assert_eq!(
            w.canary_result(true, NOW + 900_002, &p),
            vec![Action::MarkAvailable]
        );
        assert_eq!(w.health, Health::Available);

        // Counters were cleared: the next dry spell starts at the first backoff.
        go_dry(&mut w, &p);
        assert!(matches!(
            w.health,
            Health::Dry {
                retry_at_ms,
                ..
            } if retry_at_ms == NOW + 900_000
        ));
    }

    #[test]
    fn canary_failure_schedules_a_later_probe() {
        let p = Policy::default();
        let mut w = Watch::new();
        go_dry(&mut w, &p);
        w.step(&inputs(NOW + 900_000), &p);

        assert_eq!(w.canary_result(false, NOW + 900_001, &p), Vec::new());
        let retry_at = NOW + 900_001 + 1_800_000;
        assert_eq!(
            w.health,
            Health::Dry {
                since_ms: NOW,
                reason: String::from("usage limit reached"),
                retry_at_ms: retry_at,
                source: Source::Screen,
                canary_sent: false,
            }
        );

        assert_eq!(w.step(&inputs(retry_at - 1), &p), Vec::new());
        assert_eq!(w.step(&inputs(retry_at), &p), vec![Action::Canary]);
    }

    /// A dry verdict the provider gave no reset for still ends: the policy's
    /// cooldown stands in for it, so the canary can re-admit the agent and a
    /// roster of one is never stuck for ever.
    #[test]
    fn a_dry_verdict_without_a_provider_reset_ends_at_the_default_cooldown() {
        let p = Policy::default();
        let mut w = Watch::new();

        assert_eq!(
            w.step(&dry_screen(NOW), &p),
            vec![
                Action::MarkDry {
                    reason: String::from("usage limit reached"),
                    reset_at_ms: Some(NOW + 900_000),
                },
                Action::HandOff {
                    reason: String::from("usage limit reached"),
                    dry: true,
                },
            ]
        );

        // The canary is due when the cooldown ends, and re-admits the agent.
        assert_eq!(w.step(&inputs(NOW + 899_999), &p), Vec::new());
        assert_eq!(w.step(&inputs(NOW + 900_000), &p), vec![Action::Canary]);
        assert_eq!(
            w.canary_result(true, NOW + 900_001, &p),
            vec![Action::MarkAvailable]
        );
        assert_eq!(w.health, Health::Available);
    }

    #[test]
    fn a_screen_dry_pattern_goes_dry() {
        let p = Policy::default();
        let mut w = Watch::new();
        let i = Inputs {
            screen: Some(ScreenSignal {
                dry_pattern: Some(String::from("usage limit reached")),
                ..still(AgentState::Idle, 0)
            }),
            ..inputs(NOW)
        };
        assert_eq!(
            w.step(&i, &p),
            vec![
                Action::MarkDry {
                    reason: String::from("usage limit reached"),
                    reset_at_ms: Some(NOW + 900_000),
                },
                Action::HandOff {
                    reason: String::from("usage limit reached"),
                    dry: true,
                },
            ]
        );
    }

    /// The real false positive: a worker handed the watch and janitor code,
    /// showing lines that contain "quota" and "429", was marked dry while both
    /// workers kept working for another twenty minutes.
    #[test]
    fn a_working_agent_showing_a_quota_phrase_is_not_dry() {
        let p = Policy::default();
        let mut w = Watch::new();
        let i = Inputs {
            screen: Some(ScreenSignal {
                dry_pattern: Some(String::from("quota")),
                ..still(AgentState::Working, 0)
            }),
            ..inputs(NOW)
        };

        assert_eq!(w.step(&i, &p), Vec::new());
        assert_eq!(w.health, Health::Working);
    }

    /// The same text on a pane the host cannot place proves nothing either.
    #[test]
    fn an_agent_the_host_cannot_place_is_not_dry_from_its_screen() {
        let p = Policy::default();
        let mut w = Watch::new();
        let i = Inputs {
            screen: Some(ScreenSignal {
                dry_pattern: Some(String::from("usage limit reached")),
                ..still(AgentState::Unknown, 0)
            }),
            ..inputs(NOW)
        };

        assert_eq!(w.step(&i, &p), Vec::new());
        assert_eq!(w.health, Health::Working);
    }

    /// A harness that reports its own errors is judged by them: the record was
    /// read and says only that the request was retryable, so a phrase on the
    /// screen does not overrule it.
    #[test]
    fn a_record_error_outranks_a_screen_pattern() {
        let p = Policy::default();
        let mut w = Watch::new();
        let i = Inputs {
            record_error: Some(RecordError {
                kind: ErrorKind::Overloaded,
                message: String::from("the server is overloaded"),
                at_ms: Some(NOW),
                resets_at_ms: None,
            }),
            screen: Some(ScreenSignal {
                dry_pattern: Some(String::from("usage limit reached")),
                ..still(AgentState::Idle, 0)
            }),
            ..inputs(NOW)
        };

        assert_eq!(w.step(&i, &p), Vec::new());
        assert_eq!(w.health, Health::Working);
    }
}
