//! Run state: the fold of the event log, and the mutation each event causes.
//!
//! [`RunState::apply`] checks an event against the transition rules in
//! [`crate::rules`] and only then mutates. [`RunState::fold`] replays a whole
//! log under exactly the same rules, so an illegal log cannot quietly become
//! state.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::ask::{AskId, AskKind};
use crate::event::{
    Actor, AgentId, CheckReport, Event, EventKind, FallbackAction, Finding, ProviderClass,
    ReportStatus, ResourceAction, ResourceKind, ReviewSource, TaskId,
};
use crate::rules::{self, RuleError};
use crate::scope;

/// Everything known about a run.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RunState {
    /// The run, once it has started.
    pub run: Option<RunInfo>,
    /// Tasks, keyed by id.
    pub tasks: BTreeMap<TaskId, Arc<Task>>,
    /// Agents seen in this run, keyed by id.
    pub agents: BTreeMap<AgentId, AgentInfo>,
    /// Escalations raised during the run, in order.
    pub escalations: Arc<Vec<Escalation>>,
    /// Sequence numbers of escalations a person dismissed.
    pub dismissed_needs: std::collections::BTreeSet<u64>,
    /// The subset of [`Self::dismissed_needs`] the engine retired itself because
    /// the cause it checks was gone, as against a person's dismissal.
    ///
    /// A person's dismissal sticks for the same words; an engine's retirement
    /// does not, so the same cause arising again is raised again.
    pub retired_needs: std::collections::BTreeSet<u64>,
    /// The reason the fold closed an escalation itself (`task landed`,
    /// `task dropped`), keyed by its sequence number.
    ///
    /// Such an escalation is also in [`Self::dismissed_needs`]; this map is the
    /// recorded reason, so a view can say why it is gone.
    pub closed_needs: BTreeMap<u64, String>,
    /// Asks raised during the run, keyed by task and ask id.
    ///
    /// The queue's files hold the same asks; the fold is what the board and
    /// the derived status read, so an answer recorded here is the one every
    /// view sees.
    pub asks: Arc<BTreeMap<(TaskId, AskId), AskRecord>>,
    /// The open asks a worker raised that wait on the coordinator, not the
    /// person: a question or a plan, until the coordinator answers or escalates
    /// it. A permission always goes to the person, and so does anything in a
    /// chat task, whose worker talks with the person.
    ///
    /// Read it through [`RunState::awaits_coordinator`]; every board's card
    /// list leaves these asks out.
    pub coordinator_asks: Arc<std::collections::BTreeSet<(TaskId, AskId)>>,
    /// The asks the coordinator answered itself, so a board can show its answer
    /// on the task.
    pub coordinator_answered: Arc<std::collections::BTreeSet<(TaskId, AskId)>>,
    /// Rule overrides that name no task, so they apply to the whole run.
    ///
    /// Per-task overrides live on [`Task::overrides`]; these have no task to
    /// hang off, and dropping them would lose the only record of a run-wide
    /// override. Newest last, in event order.
    pub run_overrides: Vec<OverrideRecord>,
    /// Resources shprd created for this run, keyed by kind and name.
    ///
    /// This ledger is what makes cleanup safe: the janitor may only remove
    /// what shprd itself recorded here, never whatever happens to look like
    /// its own work.
    pub resources: Arc<BTreeMap<(ResourceKind, String), ResourceRecord>>,
    /// Whether the run has finished.
    pub finished: bool,
    /// Whether the run is paused: the engine starts no new task and lands
    /// nothing while it is, and running workers and reviews carry on.
    pub paused: bool,
    /// The tasks the finished run ended with unfinished, in log order.
    ///
    /// Non-empty only when a human ended the run anyway (`shprd run finish
    /// --abandon`): it names the work that was left behind, and the branches
    /// that keep it alive after the run is archived.
    pub abandoned: Vec<TaskId>,
    /// The last run-wide gate: the head it ran on, whether it passed, and the
    /// sequence number of the event that recorded it.
    ///
    /// Only the newest one is kept: the full history is the log's job.
    pub last_full_gate: Option<(String, bool, u64)>,
    /// The last base sync: the base commit that was merged in, the integration
    /// head it produced, and the sequence number that recorded it.
    ///
    /// Only the newest one is kept: the full history is the log's job. It says
    /// whether the run was ever brought up to date, which a later reader of a
    /// merged pull request wants to know.
    pub last_sync: Option<(String, String, u64)>,
    /// How each worker gate fared on the base, the newest run per command.
    ///
    /// A hand-in's failing gate is judged against it: no worse is
    /// pre-existing, anything else is a regression.
    pub gate_baselines: crate::baseline::Baselines,
    /// The run's pull request, once `shprd land` opened one.
    ///
    /// One run proposes one pull request, so the newest `PrOpened` wins and a
    /// merge only flips [`PrInfo::merged`].
    pub pr: Option<PrInfo>,
    /// The orchestrator shprd started, once `up` launched one.
    ///
    /// The process group it carries is what lets a later `up` recognise its
    /// own session: a pane whose foreground group is not this one was
    /// relaunched by the host, not by shprd.
    pub orchestrator: Option<OrchestratorInfo>,
    /// The watchdog shprd started, once `up` launched one.
    ///
    /// The watchdog is the run's automation rather than an agent: it turns a
    /// reviewer's findings into a verdict and hands off a dry worker. `up`
    /// keeps it alive across invocations, which is what the pane and its
    /// process group are for.
    pub watch: Option<WatchInfo>,
    /// The last log sequence the orchestrator was told about, if it ever was.
    ///
    /// The watchdog prompts the orchestrator's pane when something needs it to
    /// act, and records that delivery as this watermark. A restarted watchdog
    /// reads it back and so neither replays old notices nor drops new ones.
    /// `None` means nothing has been delivered yet: the next pass tells the
    /// orchestrator only about the state as it is now, never the log's history.
    pub notified_up_to_seq: Option<u64>,
    /// Sequence number of the last applied event, 0 before the first.
    pub last_seq: u64,
    /// The log sequence of each task's latest Accept, which is the place it
    /// holds in the landing queue (the earlier the Accept, the earlier it lands).
    /// An Accept of the commit already accepted keeps its place.
    pub accepted_at: BTreeMap<TaskId, u64>,
    /// Events of a kind this build does not know, as `(seq, kind)`: a newer
    /// build wrote them, and the fold skipped them. A reader warns about them.
    pub skipped: Vec<(u64, String)>,
}

/// What the log knows about one pull request: the run's, or a task's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrInfo {
    /// The forge's number for it.
    pub number: u64,
    /// The URL a human opens to read, approve or merge it.
    pub url: String,
    /// The branch it proposes to merge.
    pub head: String,
    /// The integration head a human approved in shprd, if one has.
    ///
    /// GitHub refuses a self-approval, so a solo maintainer's approval is
    /// recorded here instead. It names one head: an approval of an older head
    /// says nothing about the commits pushed since.
    pub approved_head: Option<String>,
    /// Whether the forge has merged it.
    pub merged: bool,
}

/// The orchestrator shprd started for this run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestratorInfo {
    /// The title of its tab.
    pub title: String,
    /// The pane it runs in.
    pub pane: String,
    /// The pane's foreground process group when shprd started it.
    pub process_group: u32,
}

/// The watchdog shprd started for this run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchInfo {
    /// The pane it runs in, inside the human's chat tab.
    pub pane: String,
    /// The pane's foreground process group when shprd started it, when the
    /// host could report one.
    pub process_group: Option<u32>,
}

/// The run's identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunInfo {
    /// Run identifier.
    pub run_id: String,
    /// Repository the run works on.
    pub repo: String,
    /// Branch the run was cut from.
    pub base_branch: String,
    /// Branch landed work is integrated on.
    pub integration_branch: String,
}

impl RunInfo {
    /// The branch a clash redo is compared with: the one its landing targets,
    /// the integration branch for a local landing and the run's base branch for
    /// a pull request.
    ///
    /// The service's carry-over decision and the review packet's delta both
    /// call this, so they read the same base.
    pub fn review_base(&self, local: bool) -> &str {
        if local {
            &self.integration_branch
        } else {
            &self.base_branch
        }
    }
}

/// One ask as the log records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskRecord {
    /// Its id, unique inside the task.
    pub id: AskId,
    /// The task it belongs to.
    pub task: TaskId,
    /// Question, permission or plan.
    pub kind: AskKind,
    /// What the person is asked.
    pub text: String,
    /// The choices a card offers, when it has any.
    pub options: Vec<String>,
    /// When it was raised, ms since the Unix epoch.
    pub created_at_ms: u64,
    /// When it stops being open, ms since the Unix epoch, when it does.
    pub expires_at_ms: Option<u64>,
    /// The log sequence that raised it.
    pub raised_seq: u64,
    /// Its answer, once one was recorded.
    pub answer: Option<AskAnswerRecord>,
}

/// The reason recorded when a landing closes a task's open cards.
pub const CLOSED_LANDED: &str = "task landed";
/// The reason recorded when a drop closes a task's open cards.
pub const CLOSED_DROPPED: &str = "task dropped";
/// The reason recorded when a reopen closes the task's cards.
pub const CLOSED_REOPENED: &str = "task reopened";
/// The reason recorded when an override answers a spent review's card.
pub const CLOSED_OVERRIDDEN: &str = "overridden";
/// The reason recorded when a new attempt answers a spent review's card.
pub const CLOSED_RETRIED: &str = "retried";
/// The reason recorded when a stuck-checks card's pull request, head or attempt
/// is gone.
pub const CLOSED_CHECKS_GONE: &str = "its pull request, commit or attempt is gone";
/// The reason recorded when a permission card's prompt is gone. It is not a
/// choice of the card and no hook reads it as one.
pub const CLOSED_PROMPT_GONE: &str = "prompt gone";
/// The reason recorded when a stuck-checks card's checks started.
pub const CLOSED_CHECKS_STARTED: &str = "its checks started";

impl RunState {
    /// The unanswered asks of `task`.
    ///
    /// The asks are keyed by task first, so this is a range of the map rather
    /// than a walk of every ask the run ever raised: the fold calls it on
    /// every report, verdict, landing and override.
    fn open_asks_mut<'a>(&'a mut self, task: &'a str) -> impl Iterator<Item = &'a mut AskRecord> {
        // Copy the map for change only when this task has an open ask: a
        // reader sharing it keeps it otherwise.
        let any_open = self
            .asks
            .range((task.to_string(), String::new())..)
            .take_while(|((owner, _), _)| owner == task)
            .any(|(_, record)| record.answer.is_none());
        any_open
            .then(|| Arc::make_mut(&mut self.asks))
            .into_iter()
            .flat_map(move |asks| {
                asks.range_mut((task.to_string(), String::new())..)
                    .take_while(move |((owner, _), _)| owner == task)
                    .map(|(_, record)| record)
                    .filter(|record| record.answer.is_none())
            })
    }

    /// Closes every open ask and escalation of `task`, recording `reason`.
    fn close_task_cards(&mut self, task: &str, reason: &str, seq: u64) {
        for record in self.open_asks_mut(task) {
            record.answer = Some(AskAnswerRecord {
                text: reason.to_string(),
                seq,
            });
        }
        for escalation in self.escalations.iter() {
            if escalation.task.as_deref() == Some(task)
                && !self.dismissed_needs.contains(&escalation.seq)
            {
                self.dismissed_needs.insert(escalation.seq);
                self.closed_needs.insert(escalation.seq, reason.to_string());
            }
        }
    }

    /// Closes the open reviewer-crash cards of `task`: a review verdict has
    /// since arrived, so the crash they ask about is past.
    fn close_reviewer_crash_cards(&mut self, task: &str, reason: &str) {
        for escalation in self.escalations.iter() {
            if escalation.task.as_deref() == Some(task)
                && escalation
                    .body
                    .starts_with(crate::review::REVIEWER_CRASH_PREFIX)
                && !self.dismissed_needs.contains(&escalation.seq)
            {
                self.dismissed_needs.insert(escalation.seq);
                self.closed_needs.insert(escalation.seq, reason.to_string());
            }
        }
    }

    /// Closes the escalations that say a passed task's land is held because its
    /// branch moved, its review cannot be pinned, or its tip cannot be read.
    fn close_held_land_cards(&mut self, task: &str, reason: &str) {
        let bodies = [
            crate::tick::needs_you_body_moved(task),
            crate::tick::needs_you_body_unpinned(task),
            crate::tick::needs_you_body_unreadable(task),
        ];
        for escalation in self.escalations.iter() {
            if escalation.task.as_deref() == Some(task)
                && bodies.contains(&escalation.body)
                && !self.dismissed_needs.contains(&escalation.seq)
            {
                self.dismissed_needs.insert(escalation.seq);
                self.closed_needs.insert(escalation.seq, reason.to_string());
            }
        }
    }

    /// Closes the open `shprd agent propose reopen` cards of `task`: the reopen
    /// they ask for has happened, however it was pressed.
    fn close_reopen_proposals(&mut self, task: &str, reason: &str, seq: u64) {
        for record in self.open_asks_mut(task) {
            if record.id.starts_with("propose-reopen-") {
                record.answer = Some(AskAnswerRecord {
                    text: reason.to_string(),
                    seq,
                });
            }
        }
    }

    /// Closes the open stuck-checks cards of `task`: what they describe (a pull
    /// request at a head, an attempt) no longer exists.
    fn close_checks_stuck_asks(&mut self, task: &str, reason: &str, seq: u64) {
        for record in self.open_asks_mut(task) {
            if record.id.starts_with(crate::gate::CHECKS_STUCK_ASK_PREFIX) {
                record.answer = Some(AskAnswerRecord {
                    text: reason.to_string(),
                    seq,
                });
            }
        }
    }

    /// Closes the open out-of-rounds and stuck-review asks of `task`: the
    /// situation they ask about was answered another way.
    fn close_review_asks(&mut self, task: &str, reason: &str, seq: u64) {
        for record in self.open_asks_mut(task) {
            if record.id.starts_with(crate::gate::ROUNDS_SPENT_ASK_PREFIX)
                || record.id.starts_with(crate::review::STUCK_ASK_PREFIX)
            {
                record.answer = Some(AskAnswerRecord {
                    text: reason.to_string(),
                    seq,
                });
            }
        }
    }
}

impl RunState {
    /// Whether the open ask waits on the coordinator rather than the person: a
    /// worker's question or plan the coordinator has neither answered nor
    /// escalated. No board draws a card for it.
    pub fn awaits_coordinator(&self, task: &str, ask: &str) -> bool {
        self.coordinator_asks
            .contains(&(task.to_string(), ask.to_string()))
    }

    /// Whether the coordinator answered the ask itself.
    pub fn answered_by_coordinator(&self, task: &str, ask: &str) -> bool {
        self.coordinator_answered
            .contains(&(task.to_string(), ask.to_string()))
    }
}

impl AskRecord {
    /// Whether it still waits for an answer at `now_ms`.
    pub fn is_open_at(&self, now_ms: u64) -> bool {
        self.answer.is_none() && self.expires_at_ms.is_none_or(|until| until > now_ms)
    }

    /// Whether a newer attempt of `task` started after this ask was raised.
    ///
    /// An ask belongs to the attempt that was newest when it was raised, and a
    /// new attempt retires what the old one left open: its agent is gone, so
    /// nobody waits on the answer, and a task that read `Needs you` for it
    /// would keep saying so while the new attempt works. An ask raised before
    /// any attempt started belongs to the first one.
    pub fn is_retired_by_newer_attempt(&self, task: &Task) -> bool {
        let spawns = |seq: Option<u64>| seq.is_some();
        let all = task
            .attempts
            .iter()
            .filter(|attempt| spawns(attempt.spawn_seq))
            .count();
        let before = task
            .attempts
            .iter()
            .filter(|attempt| attempt.spawn_seq.is_some_and(|seq| seq < self.raised_seq))
            .count();
        // The ask's own attempt is the newest one at its raising, or the first
        // when it was raised before any attempt started.
        all > before.max(1)
    }
}

/// One ask's answer as the log records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskAnswerRecord {
    /// What the person answered.
    pub text: String,
    /// The log sequence that recorded the answer.
    pub seq: u64,
}

/// A task in the run plan, plus its progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// Task id.
    pub id: TaskId,
    /// Human-readable title.
    pub title: String,
    /// Normalized repo-relative paths the task may change.
    pub scope: Vec<String>,
    /// What must be true when the task is done.
    pub acceptance: Vec<String>,
    /// Free-form tags.
    pub tags: Vec<String>,
    /// Skills the agent is told to load.
    pub skills: Vec<String>,
    /// Tasks that must be integrated first.
    pub deps: Vec<TaskId>,
    /// Where the task is in its lifecycle.
    pub status: TaskStatus,
    /// Attempts made so far, in order.
    pub attempts: Vec<Attempt>,
    /// Rules a human overrode for this task, in order.
    pub overrides: Vec<OverrideRecord>,
    /// Why a human dropped it, once one did.
    ///
    /// Kept beside the status rather than looked up in the log, because every
    /// view that draws a task reads the folded state: the pull request's
    /// `## Dropped` section is the reason a reader is looking for.
    pub dropped_reason: Option<String>,
    /// The last progress line an agent recorded, with how far it said it had
    /// got.
    ///
    /// Only the newest one is kept: the full history is the log's job, and a
    /// progress line is about where the work is now.
    pub last_status: Option<TaskProgress>,
    /// The task's own pull request, once landing opened one.
    ///
    /// The per-task workflow lands every task through its own pull request, so
    /// the task carries what the run used to: the forge's number, its URL, the
    /// head a human approved and whether it merged. `None` until a landing
    /// asks the forge for one.
    pub pr: Option<PrInfo>,
    /// The commit a human approved for this task's landing, if one has.
    ///
    /// The approval lives on the task rather than only on its pull request
    /// because a repository with no forge lands locally and has no pull request
    /// to hang it on. A forge landing keeps the same value on [`Task::pr`].
    pub approved_head: Option<String>,
    /// Reviews the engine carried over from a person's earlier decision, one
    /// per attempt it did so for (see [`CarriedOver`]).
    pub carried_over: Vec<CarriedOver>,
    /// The head a landing found nothing of its own to merge at, if one did.
    ///
    /// The branch had no work beyond its base, so nothing moved, but the task
    /// is still done: the landing settles it as `Integrated`, and this says it
    /// was "done, nothing to merge". A new attempt clears it, because fresh
    /// work is exactly what a landing has not looked at yet.
    pub nothing_to_merge: Option<String>,
    /// A person (or the coordinator) has not started this queued task yet: the
    /// engine's passes leave it alone. A spawn or a reopen clears it, and a task
    /// queued before holds existed never has it.
    pub held: bool,
    /// What the task is for. A research or chat task changes no code: it runs no
    /// checks, is not reviewed and lands nothing, and its hand-in finishes it.
    pub mode: crate::event::TaskMode,
    /// A research worker's latest findings, for the person to read.
    pub findings: Option<String>,
    /// What the fallback ladder already did about provider cuts, in order.
    ///
    /// The ladder is idempotent by reading this: a nudge or a give-up names the
    /// cut it answers, so the same one is never acted on twice, and a backup is
    /// a `Backup` record whether or not its process started.
    pub fallbacks: Vec<FallbackRecord>,
    /// When the task was added, ms since the Unix epoch (the `TaskAdded` event's
    /// time). A board uses it to show the newest work first and to tell a run's
    /// old leftovers from tasks added just now.
    pub added_at_ms: u64,
    /// When something last happened to the task that a person or the engine
    /// decided: any event naming it except the engine's own notes (progress lines,
    /// escalations, nudges, backups), which a pass writes about an abandoned task
    /// again and again and which must not make it look fresh.
    pub touched_at_ms: u64,
}

/// One thing the fallback ladder did, as the ledger recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackRecord {
    /// Which kind of action it was.
    pub action: FallbackAction,
    /// The program the action was about.
    pub agent: AgentId,
    /// The model that program ran, for a backup that recorded it.
    pub model: Option<String>,
    /// The program that took over, for a backup.
    pub to_agent: Option<AgentId>,
    /// The model of the line that took over, for a backup that named one.
    pub to_model: Option<String>,
    /// The cut the action answers.
    pub cut: String,
    /// What kind of provider trouble it was.
    pub class: ProviderClass,
    /// Why, in a few words.
    pub reason: String,
    /// Which try it was.
    pub tries: u32,
    /// Whether a backup actually started, for a backup action.
    pub started: Option<bool>,
    /// When the event was appended, ms since the Unix epoch.
    pub at_ms: u64,
    /// Sequence number of the event that recorded it.
    pub seq: u64,
}

/// The last progress line an agent recorded for a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskProgress {
    /// The short line the agent reported.
    pub message: String,
    /// How far along it said the task was, from 0 to 100.
    pub progress: Option<u8>,
    /// Sequence number of the event that recorded it.
    pub seq: u64,
}

/// Where a task sits in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    /// Added to the plan, no agent has run it.
    Queued,
    /// An agent is working on it.
    Working,
    /// The agent reported a completed outcome for the current attempt.
    Reported,
    /// Its gates passed.
    Passed,
    /// It failed, or an attempt reported blocked or failed, and it may be
    /// retried on a new attempt.
    Failed,
    /// Its work landed on the integration branch.
    Integrated,
    /// A human decided the task will not be done.
    ///
    /// Terminal like [`TaskStatus::Integrated`]: the run is not waiting on it
    /// any more, so ending the run strands nothing. Unlike an integrated task,
    /// none of it is on the integration branch, so the run's pull request lists
    /// it rather than carrying it.
    Dropped,
}

/// One attempt at a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    /// Attempt number, starting at 1.
    pub n: u32,
    /// The agent that ran it.
    pub agent: AgentId,
    /// Model the agent ran on.
    pub model: Option<String>,
    /// Worktree the agent worked in.
    pub worktree: String,
    /// Branch the agent committed on.
    pub branch: String,
    /// The attempt's report, once it has reported.
    pub report: Option<Report>,
    /// Gates run against this attempt, in order.
    pub gates: Vec<GateResult>,
    /// Reviews dispatched for this attempt, in order.
    pub reviews: Vec<ReviewRequest>,
    /// The log sequence that started this attempt, or [`None`] for one the
    /// fold was handed rather than grew.
    ///
    /// It is what tells this attempt's asks from the ones an earlier attempt
    /// raised: an ask belongs to the attempt whose spawn came before it and
    /// whose report came after, so a reviewer judging this attempt reads this
    /// attempt's cards and no others.
    pub spawn_seq: Option<u64>,
    /// True when a person stopped the agent on this attempt.
    ///
    /// It is a fact about the terminal, not about the work: the space was
    /// closed, so nobody is on the attempt any more. It is recorded rather than
    /// derived because the host forgets a closed space, and a task that kept
    /// reading Working would never be startable again (M10 gate bug 1).
    pub stopped: bool,
    /// True when a person reopened this attempt after it handed in.
    ///
    /// The attempt reads Working again but nobody is on it: the agent that
    /// handed in has exited or sits idle. A start may replace it (reusing its
    /// worktree) instead of being refused as work in flight; a new attempt
    /// starts with this false.
    pub reopened: bool,
    /// The landing clash this attempt's own worker was sent to resolve, in the
    /// session it still had, rather than the engine starting a fresh attempt.
    pub clash_fix: Option<ClashFix>,
}

/// A landing clash handed back to the attempt's own worker.
///
/// The earlier review is not repeated: the commit it covered is kept here, so
/// the next review reads only what the worker changed beyond merging the base
/// and resolving the conflicts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClashFix {
    /// The `seq` of the engine's record of the hand-back.
    pub seq: u64,
    /// The commit the earlier review (or the person's decision) covered; `None`
    /// when the clash was found before any review, so the review is whole.
    pub reviewed_head: Option<String>,
    /// True until the worker hands in again.
    pub awaiting: bool,
    /// How many clashes this attempt's worker has been sent, this one included:
    /// each is a landing round that the gate that records it no longer shows
    /// once the worker hands in again.
    pub rounds: u32,
}

/// A review handed to a reviewer for an attempt.
///
/// It records who reviewed and whether the review was independent, so a
/// landing decision reads the fact instead of guessing it from prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRequest {
    /// The agent string the review was handed to.
    pub reviewer: AgentId,
    /// True when the reviewer shares the author's vendor.
    pub degraded: bool,
    /// Why this reviewer and not the first choice, when the engine moved the
    /// review on (out of quota); shown on the task's card.
    pub note: Option<String>,
    /// The commit the reviewer's diff ended at (the request's own `head`), or,
    /// for a request recorded before that was kept, the commit the hand-in
    /// named. [`crate::rules::may_land`] compares it with the commit a landing
    /// would push.
    pub head: Option<String>,
    /// The `seq` of the event that recorded this request.
    ///
    /// A restart records a second request for the same attempt, so the two are
    /// told apart by position: a verdict answers the request whose seq it
    /// carries, and only the latest one is still answerable.
    pub seq: u64,
    /// When the request was recorded (milliseconds since the epoch). A findings
    /// file counts as this review's verdict only when it was written at or
    /// after this time: an earlier file was planted or left by another review.
    pub at_ms: u64,
}

/// What an agent reported about an attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Outcome of the attempt.
    pub status: ReportStatus,
    /// What the agent says it did.
    pub summary: String,
    /// Test commands the agent ran, with their result.
    pub tests: Vec<String>,
    /// The gates the agent ran for the hand-in, with their result.
    ///
    /// Empty for a report recorded before hand-ins carried checks. A completed
    /// hand-in recorded now always names at least one, and every one of them
    /// passed.
    pub checks: Vec<CheckReport>,
    /// Normalized paths the agent changed.
    pub changed_paths: Vec<String>,
    /// Commit the agent made, if any.
    pub commit: Option<String>,
    /// Skills the agent used.
    pub skills_used: Vec<String>,
    /// Where the attempt left its proof, when the worker named one.
    ///
    /// A proof is a real artifact — a screenshot, a command's actual output, a
    /// test run — recorded beside the summary rather than inside it, so the
    /// reviewer can look at what the worker says it produced while the summary
    /// stays one plain line for the person.
    pub proofs: Vec<String>,
}

/// A person's decision on an earlier attempt that the engine carried over to a
/// redo of it, because the redo only resolved a merge clash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarriedOver {
    /// The attempt (the redo) the decision was carried to.
    pub attempt: u32,
    /// The `seq` of the person's original answer (the override).
    pub decision_seq: u64,
    /// The head the person decided on.
    pub accepted_head: String,
    /// The redo's head, which the decision now stands for.
    pub head: String,
    /// The `seq` of the engine's record of the carry-over.
    pub seq: u64,
}

/// The outcome of one gate against one attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateResult {
    /// Gate name.
    pub gate: String,
    /// Whether it passed.
    pub passed: bool,
    /// What it found.
    pub findings: Vec<Finding>,
    /// Provenance of a review verdict, when the gate was `review`.
    ///
    /// A review gate with no source was recorded by something other than the
    /// reviewer's packet, which is exactly what a landing decision must not
    /// read as an independent review.
    pub source: Option<ReviewSource>,
    /// Sequence number of the event that recorded it.
    pub seq: u64,
}

/// A rule a human overrode, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrideRecord {
    /// The rule that was overridden.
    pub rule: String,
    /// Why it was overridden.
    pub reason: String,
    /// The attempt whose failure it accepts, when it answered a card naming one.
    pub attempt: Option<u32>,
    /// The failed gate it accepts, when known.
    pub gate: Option<String>,
    /// Sequence number of the event that recorded it.
    pub seq: u64,
}

/// Where a resource is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceStatus {
    /// It exists and is in service.
    Live,
    /// It exists but has been taken out of service.
    Archived,
    /// It has been deleted.
    Removed,
}

/// What the run knows about one resource it created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceRecord {
    /// The task it belongs to, when it belongs to one.
    pub task: Option<TaskId>,
    /// Where it is in its lifecycle.
    pub status: ResourceStatus,
    /// Sequence number of the event that created it.
    pub created_seq: u64,
}

/// What is known about an agent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentInfo {
    /// Whether the agent is on cooldown.
    pub dry: bool,
    /// When it is expected back, ms since the Unix epoch.
    pub dry_until_ms: Option<u64>,
    /// Why it is dry.
    pub dry_reason: Option<String>,
}

/// Something that needs a human decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Escalation {
    /// The task it concerns, when it is not run-wide.
    pub task: Option<TaskId>,
    /// What needs deciding.
    pub body: String,
    /// The action taken if nobody answers.
    pub default_action: String,
    /// Sequence number of the event that recorded it.
    pub seq: u64,
    /// Whether an agent (the coordinator, say) wrote it rather than the engine.
    ///
    /// An agent's escalation is its opinion at the time; the engine's cards are facts. A
    /// later review that passes outranks the opinion (see `shprd_views::cards`).
    pub by_agent: bool,
    /// When the event was recorded, in milliseconds since the epoch.
    pub at_ms: u64,
}

impl Task {
    /// The attempt last spawned for this task, if any.
    pub fn latest_attempt(&self) -> Option<&Attempt> {
        self.attempts.last()
    }
}

impl RunState {
    /// The task `id` for change, copied first only when a reader still shares it.
    pub fn task_mut(&mut self, id: &str) -> Option<&mut Task> {
        self.tasks.get_mut(id).map(Arc::make_mut)
    }

    /// Replays a whole log from the initial state.
    ///
    /// Every event goes through [`RunState::apply`], so a log that breaks a
    /// transition rule fails the fold with that rule's error.
    pub fn fold(events: &[Event]) -> Result<RunState, RuleError> {
        let mut state = RunState::default();
        for event in events {
            state.apply(event)?;
        }
        Ok(state)
    }

    /// Whether `kind` is allowed in this state as of `now_ms`.
    ///
    /// The engine calls this before appending an event: an error means the
    /// action is refused, not recorded.
    pub fn check(&self, kind: &EventKind, now_ms: u64) -> Result<(), RuleError> {
        rules::check(self, kind, now_ms)
    }

    /// Checks `kind` as `actor` caused it against the rules, applying nothing.
    ///
    /// This is the check a verb about to write wants: the rules read the actor
    /// — only the engine may record a review verdict — so a pre-check that
    /// assumed a human would refuse what the append would accept.
    pub fn check_as(&self, actor: &Actor, kind: &EventKind, now_ms: u64) -> Result<(), RuleError> {
        rules::check_as(self, actor, kind, now_ms)
    }

    /// Checks `event` against the rules, then applies it and records its seq.
    pub fn apply(&mut self, event: &Event) -> Result<(), RuleError> {
        rules::replay_as(self, &event.actor, &event.kind, event.at_ms)?;
        self.mutate(event);
        // The engine's own notes about a task (a progress line, an escalation, a
        // nudge, a backup) say nothing about the person's work: counting them
        // would make an abandoned task look fresh every time a pass looked at it.
        let engine_note = matches!(
            event.kind,
            EventKind::TaskStatus { .. }
                | EventKind::ChecksFailed { .. }
                | EventKind::Escalated { .. }
                | EventKind::Nudged { .. }
                | EventKind::BaseClashWarned { .. }
                | EventKind::Backup { .. }
                | EventKind::ProviderGaveUp { .. }
        );
        if !engine_note
            && let Some(id) = event.kind.task()
            && let Some(task) = self.task_mut(id)
        {
            task.touched_at_ms = event.at_ms;
        }
        self.last_seq = event.seq;
        Ok(())
    }

    /// Applies an event that has already passed the rules.
    fn mutate(&mut self, event: &Event) {
        match &event.kind {
            EventKind::RunStarted {
                run_id,
                repo,
                base_branch,
                integration_branch,
            } => {
                self.run = Some(RunInfo {
                    run_id: run_id.clone(),
                    repo: repo.clone(),
                    base_branch: base_branch.clone(),
                    integration_branch: integration_branch.clone(),
                });
            }
            EventKind::TaskAdded {
                task,
                title,
                scope: paths,
                acceptance,
                tags,
                skills,
                deps,
            } => {
                self.tasks.insert(
                    task.clone(),
                    Arc::new(Task {
                        id: task.clone(),
                        title: title.clone(),
                        scope: paths
                            .iter()
                            .filter_map(|path| scope::normalize(path).ok())
                            .collect(),
                        acceptance: acceptance.clone(),
                        tags: tags.clone(),
                        skills: skills.clone(),
                        deps: deps.clone(),
                        status: TaskStatus::Queued,
                        attempts: Vec::new(),
                        overrides: Vec::new(),
                        carried_over: Vec::new(),
                        dropped_reason: None,
                        last_status: None,
                        pr: None,
                        approved_head: None,
                        nothing_to_merge: None,
                        held: false,
                        mode: crate::event::TaskMode::Code,
                        findings: None,
                        fallbacks: Vec::new(),
                        added_at_ms: event.at_ms,
                        touched_at_ms: event.at_ms,
                    }),
                );
            }
            EventKind::Spawned {
                task,
                attempt,
                agent,
                model,
                worktree,
                branch,
            } => {
                self.agents.entry(agent.clone()).or_default();
                self.close_review_asks(task, CLOSED_RETRIED, event.seq);
                self.close_checks_stuck_asks(task, crate::state::CLOSED_CHECKS_GONE, event.seq);
                if let Some(entry) = self.task_mut(task) {
                    entry.status = TaskStatus::Working;
                    entry.held = false;
                    // A fresh attempt is fresh work, so a "nothing to merge"
                    // a landing found on the attempt before it says nothing
                    // about this one.
                    entry.nothing_to_merge = None;
                    entry.attempts.push(Attempt {
                        n: *attempt,
                        agent: agent.clone(),
                        model: model.clone(),
                        worktree: worktree.clone(),
                        branch: branch.clone(),
                        spawn_seq: Some(event.seq),
                        report: None,
                        gates: Vec::new(),
                        reviews: Vec::new(),
                        stopped: false,
                        reopened: false,
                        clash_fix: None,
                    });
                }
            }
            EventKind::Reported {
                task,
                status,
                summary,
                tests,
                checks,
                changed_paths,
                commit,
                skills_used,
                proofs,
                ..
            } => {
                // A hand-in the engine took answers the cards its refused
                // attempts left open.
                let seq = event.seq;
                for record in self.open_asks_mut(task) {
                    if record
                        .id
                        .starts_with(crate::gate::HAND_IN_REFUSED_ASK_PREFIX)
                    {
                        record.answer = Some(AskAnswerRecord {
                            text: String::from("handed in"),
                            seq,
                        });
                    }
                }
                // Only a completed report moves the task on to gating; a
                // blocked or failed one leaves it retryable, so the task goes
                // Failed even though the report itself is recorded below.
                // A research or chat task changes no code, so there is nothing to
                // check, review or land: its completed hand-in finishes it.
                let changes_code = self
                    .tasks
                    .get(task)
                    .is_none_or(|entry| entry.mode.changes_code());
                let next = if *status == ReportStatus::Completed && !changes_code {
                    TaskStatus::Integrated
                } else if *status == ReportStatus::Completed {
                    TaskStatus::Reported
                } else {
                    TaskStatus::Failed
                };
                let mut rehand_in = false;
                if let Some(entry) = self.task_mut(task) {
                    // A hand-in on a passed task replaces the verdict that
                    // covered the earlier head: its review is owed again.
                    if entry.status == TaskStatus::Passed
                        && next == TaskStatus::Reported
                        && let Some(current) = entry.attempts.last_mut()
                    {
                        current.gates.clear();
                        current.reviews.clear();
                        rehand_in = true;
                    }
                    // A hand-in that answers a clash fix replaces the verdict that
                    // covered the earlier head, as a re-hand-in on a passed task
                    // does: its review is owed again (on the resolution alone).
                    if let Some(current) = entry.attempts.last_mut()
                        && let Some(fix) = current.clash_fix.as_mut()
                        && fix.awaiting
                    {
                        fix.awaiting = false;
                        if next == TaskStatus::Reported {
                            current.gates.clear();
                            current.reviews.clear();
                        }
                    }
                    entry.status = next;
                    if let Some(current) = entry.attempts.last_mut() {
                        current.report = Some(Report {
                            status: *status,
                            summary: summary.clone(),
                            tests: tests.clone(),
                            checks: checks.clone(),
                            changed_paths: changed_paths
                                .iter()
                                .filter_map(|path| scope::normalize(path).ok())
                                .collect(),
                            commit: commit.clone(),
                            skills_used: skills_used.clone(),
                            proofs: proofs.clone(),
                        });
                    }
                }
                if rehand_in {
                    // The "branch moved" card described the old head, which
                    // this hand-in replaces.
                    self.close_held_land_cards(task, CLOSED_REOPENED);
                }
            }
            // A record of refused checks: the report and gates decide status.
            EventKind::ChecksFailed { .. } => {}
            EventKind::TaskStatus {
                task,
                message,
                progress,
            } => {
                // A progress line never moves the task's status: the report
                // and the gates decide that.
                if let Some(entry) = self.task_mut(task) {
                    entry.last_status = Some(TaskProgress {
                        message: message.clone(),
                        progress: *progress,
                        seq: event.seq,
                    });
                }
            }
            EventKind::AskRaised {
                task,
                ask,
                ask_kind,
                text,
                options,
                created_at_ms,
                expires_at_ms,
            } => {
                Arc::make_mut(&mut self.asks).insert(
                    (task.clone(), ask.clone()),
                    AskRecord {
                        id: ask.clone(),
                        task: task.clone(),
                        kind: *ask_kind,
                        text: text.clone(),
                        options: options.clone(),
                        created_at_ms: *created_at_ms,
                        expires_at_ms: *expires_at_ms,
                        raised_seq: event.seq,
                        answer: None,
                    },
                );
                // A worker's question or plan goes to the coordinator first. A
                // permission is the person's, and so is a chat task's whole
                // conversation; so is everything the engine or coordinator raise.
                let chat = self
                    .tasks
                    .get(task)
                    .is_some_and(|found| found.mode == crate::event::TaskMode::Chat);
                if matches!(event.actor, Actor::Agent { .. })
                    && *ask_kind != AskKind::Permission
                    && !chat
                    && !crate::ask::is_engine_card(ask)
                {
                    Arc::make_mut(&mut self.coordinator_asks).insert((task.clone(), ask.clone()));
                }
            }
            EventKind::AskEscalated { task, ask } => {
                let key = (task.clone(), ask.clone());
                if self.coordinator_asks.contains(&key) {
                    Arc::make_mut(&mut self.coordinator_asks).remove(&key);
                }
            }
            EventKind::AskAnswered { task, ask, answer } => {
                let key = (task.clone(), ask.clone());
                if self.coordinator_asks.contains(&key) {
                    Arc::make_mut(&mut self.coordinator_asks).remove(&key);
                    if matches!(event.actor, Actor::Orchestrator) {
                        Arc::make_mut(&mut self.coordinator_answered).insert(key.clone());
                    }
                }
                // Only an open ask is written, so only then is the shared map copied.
                if self.asks.get(&key).is_some_and(|r| r.answer.is_none())
                    && let Some(record) = Arc::make_mut(&mut self.asks).get_mut(&key)
                {
                    record.answer = Some(AskAnswerRecord {
                        text: answer.clone(),
                        seq: event.seq,
                    });
                }
            }
            EventKind::GatePassed {
                task,
                gate,
                findings,
                source,
                ..
            }
            | EventKind::GateFailed {
                task,
                gate,
                findings,
                source,
                ..
            } => {
                let passed = matches!(event.kind, EventKind::GatePassed { .. });
                if gate == crate::gate::REVIEW_GATE {
                    // A verdict answers the card a review that ran long put up.
                    let seq = event.seq;
                    for record in self.open_asks_mut(task) {
                        if record.id.starts_with(crate::review::STUCK_ASK_PREFIX) {
                            record.answer = Some(AskAnswerRecord {
                                text: String::from("reviewed"),
                                seq,
                            });
                        }
                    }
                    self.close_reviewer_crash_cards(task, "reviewed");
                }
                if let Some(entry) = self.task_mut(task) {
                    // Passed is the review's verdict and nothing else: a passing
                    // lint or test gate (a worker records its own) leaves the
                    // status alone. The rules (`check_verdict`) are what make a
                    // new review verdict the engine's, for the latest review
                    // request of the attempt; a log written before they
                    // existed still folds. A failed gate fails the task
                    // whichever gate it is.
                    if !passed {
                        entry.status = TaskStatus::Failed;
                    } else if gate == crate::gate::REVIEW_GATE {
                        entry.status = TaskStatus::Passed;
                    }
                    if let Some(current) = entry.attempts.last_mut() {
                        current.gates.push(GateResult {
                            gate: gate.clone(),
                            passed,
                            findings: findings.clone(),
                            source: source.clone(),
                            seq: event.seq,
                        });
                    }
                }
            }
            EventKind::ReviewRequested {
                task,
                reviewer,
                degraded,
                note,
                head,
                ..
            } => {
                // A review dispatch never moves the task on: it stays Reported
                // until the review gate records its verdict. One that follows a
                // passing verdict (the branch moved after it) takes the task
                // back to Reported with that verdict set aside; the log keeps it.
                // A new review is a new commit's story: a card about the old
                // pull request head is closed.
                self.close_checks_stuck_asks(task, CLOSED_CHECKS_GONE, event.seq);
                if let Some(entry) = self.task_mut(task)
                    && let Some(current) = entry.attempts.last_mut()
                {
                    if entry.status == TaskStatus::Passed {
                        entry.status = TaskStatus::Reported;
                        current
                            .gates
                            .retain(|gate| gate.gate != crate::gate::REVIEW_GATE);
                    }
                    // The commit the reviewer's diff ended at. A request
                    // recorded before that was kept reviewed the branch as it
                    // was handed in, so the hand-in's commit stands for it; it
                    // is still compared with the live tip before anything lands.
                    let head = head.clone().or_else(|| {
                        current
                            .report
                            .as_ref()
                            .and_then(|report| report.commit.clone())
                    });
                    current.reviews.push(ReviewRequest {
                        reviewer: reviewer.clone(),
                        degraded: *degraded,
                        note: note.clone(),
                        head,
                        seq: event.seq,
                        at_ms: event.at_ms,
                    });
                }
            }
            EventKind::ReviewRepinned {
                task,
                attempt,
                from,
                head,
            } => {
                // A person's Accept named the commit the review saw; the engine
                // moving that commit along keeps the Accept standing for it.
                if let Some(entry) = self.task_mut(task) {
                    let moves = |approved: &Option<String>| {
                        approved
                            .as_deref()
                            .is_some_and(|approved| crate::tick::same_commit(approved, from))
                    };
                    if moves(&entry.approved_head) {
                        entry.approved_head = Some(head.clone());
                    }
                    if let Some(pr) = entry.pr.as_mut()
                        && moves(&pr.approved_head)
                    {
                        pr.approved_head = Some(head.clone());
                    }
                }
                // The review stands for the new head: the newest request now
                // says it, so what may land is judged at that commit.
                if let Some(entry) = self.task_mut(task)
                    && let Some(current) = entry
                        .attempts
                        .iter_mut()
                        .find(|current| current.n == *attempt)
                    && let Some(request) = current.reviews.last_mut()
                {
                    request.head = Some(head.clone());
                } else if let Some(entry) = self.task_mut(task)
                    && let Some(carried) = entry
                        .carried_over
                        .iter_mut()
                        .rfind(|carried| carried.attempt == *attempt)
                {
                    carried.head = head.clone();
                }
            }
            EventKind::Integrated { task, .. } => {
                if let Some(entry) = self.task_mut(task) {
                    entry.status = TaskStatus::Integrated;
                }
                self.close_task_cards(task, CLOSED_LANDED, event.seq);
            }
            EventKind::ScopeWidened { task, paths } => {
                if let Some(entry) = self.task_mut(task) {
                    for path in paths {
                        let path = scope::normalize(path).unwrap_or_else(|_| path.clone());
                        if !entry.scope.contains(&path) {
                            entry.scope.push(path);
                        }
                    }
                }
            }
            EventKind::TaskStopped { task, attempt } => {
                // A stop settles the attempt's terminal and nothing else: the
                // task goes Failed when it had not handed in, which is the status
                // a retry may replace, so the person's own stop leaves a task
                // they can pick up again rather than one stuck Working for ever
                // (M10 gate bug 1). An attempt that already reported keeps its
                // task's status: the hand-in is still the engine's to review and
                // land, and closing its tab takes nothing away from it.
                if let Some(entry) = self.task_mut(task) {
                    if entry.status == TaskStatus::Working {
                        entry.status = TaskStatus::Failed;
                    }
                    if let Some(current) = entry
                        .attempts
                        .iter_mut()
                        .find(|current| current.n == *attempt)
                    {
                        current.stopped = true;
                    }
                }
            }
            EventKind::ReviewCarriedOver {
                task,
                attempt,
                decision_seq,
                accepted_head,
                head,
            } => {
                // The person's decision stands for the redo: the task passes on
                // it, and the record is what a landing pins its head to.
                if let Some(entry) = self.task_mut(task)
                    && entry.status == TaskStatus::Reported
                    && entry.latest_attempt().is_some_and(|a| a.n == *attempt)
                {
                    entry.status = TaskStatus::Passed;
                    entry.carried_over.push(CarriedOver {
                        attempt: *attempt,
                        decision_seq: *decision_seq,
                        accepted_head: accepted_head.clone(),
                        head: head.clone(),
                        seq: event.seq,
                    });
                }
            }
            EventKind::ReviewSkipped { task, attempt, .. } => {
                // Review is off: the hand-in's own passing checks are all the
                // verdict there is. The rules admit it only for a Reported task
                // with no review request.
                if let Some(entry) = self.task_mut(task)
                    && entry.status == TaskStatus::Reported
                    && entry.latest_attempt().is_some_and(|a| a.n == *attempt)
                {
                    entry.status = TaskStatus::Passed;
                }
            }
            EventKind::TaskReopened { task, attempt } => {
                // The attempt is open again: its hand-in, its review requests
                // and its gate results belong to the work as it was handed in,
                // so they are cleared and the worker's next hand-in is judged
                // afresh. The log keeps the earlier ones.
                if let Some(entry) = self.task_mut(task) {
                    // Nobody is on the attempt yet: the task reads Queued until
                    // a start puts an agent on its worktree, so the board never
                    // shows Working with no agent behind it.
                    entry.status = TaskStatus::Queued;
                    entry.held = false;
                    if let Some(current) = entry
                        .attempts
                        .iter_mut()
                        .find(|current| current.n == *attempt)
                    {
                        current.report = None;
                        current.gates.clear();
                        current.reviews.clear();
                        current.reopened = true;
                    }
                }
                // The card that proposed this reopen has been acted on.
                self.close_reopen_proposals(task, CLOSED_REOPENED, event.seq);
                // Its "branch moved" / "cannot be pinned" / "cannot be read"
                // cards described the handed-in work, which is open again.
                self.close_held_land_cards(task, CLOSED_REOPENED);
            }
            EventKind::ClashFixSent { task, attempt, .. } => {
                // The worker has the clash in its own session: the attempt is
                // Working again, its hand-in is open for a second one, and the
                // commit the earlier review covered is kept for the next
                // review's packet. Gates and reviews stay until the new hand-in
                // replaces them, so the log of the failure reads as it was.
                if let Some(entry) = self.task_mut(task)
                    && entry.status == TaskStatus::Failed
                    && let Some(current) = entry
                        .attempts
                        .iter_mut()
                        .find(|current| current.n == *attempt)
                {
                    let reviewed_head = current.reviews.last().and_then(|request| {
                        request.head.clone().or_else(|| {
                            current
                                .report
                                .as_ref()
                                .and_then(|report| report.commit.clone())
                        })
                    });
                    current.report = None;
                    let rounds = current
                        .clash_fix
                        .as_ref()
                        .map_or(0, |fix| fix.rounds)
                        .saturating_add(1);
                    current.clash_fix = Some(ClashFix {
                        seq: event.seq,
                        reviewed_head,
                        awaiting: true,
                        rounds,
                    });
                    entry.status = TaskStatus::Working;
                }
            }
            // A record of the path taken: the fresh attempt that follows is its own
            // event, and nothing about the task changes here.
            EventKind::ClashFixUnreached { .. } => {}
            EventKind::TaskDropped { task, reason } => {
                // Terminal, and the reason is kept with it: a view that draws
                // the task out of the folded state has to say why it is gone.
                if let Some(entry) = self.task_mut(task) {
                    entry.status = TaskStatus::Dropped;
                    entry.dropped_reason = Some(reason.clone());
                }
                self.close_task_cards(task, CLOSED_DROPPED, event.seq);
            }
            EventKind::Dry {
                agent,
                reason,
                reset_at_ms,
            } => {
                let info = self.agents.entry(agent.clone()).or_default();
                info.dry = true;
                info.dry_until_ms = *reset_at_ms;
                info.dry_reason = Some(reason.clone());
            }
            EventKind::Available { agent, .. } => {
                let info = self.agents.entry(agent.clone()).or_default();
                info.dry = false;
                info.dry_until_ms = None;
                info.dry_reason = None;
            }
            EventKind::HandedOff {
                task,
                to_agent,
                to_model,
                ..
            } => {
                if let Some(entry) = self.task_mut(task)
                    && let Some(current) = entry.attempts.last_mut()
                {
                    current.agent = to_agent.clone();
                    // A stopped attempt handed on is running again.
                    if current.stopped && entry.status == TaskStatus::Failed {
                        current.stopped = false;
                        entry.status = TaskStatus::Working;
                    }
                    // A reopened attempt handed on has its agent: it is Working.
                    if current.reopened && entry.status == TaskStatus::Queued {
                        entry.status = TaskStatus::Working;
                    }
                    current.model = to_model.clone();
                }
            }
            EventKind::Nudged {
                task,
                agent,
                cut,
                class,
                reason,
                tries,
                ..
            } => {
                if let Some(entry) = self.task_mut(task) {
                    entry.fallbacks.push(FallbackRecord {
                        action: FallbackAction::Nudged,
                        agent: agent.clone(),
                        to_agent: None,
                        model: None,
                        to_model: None,
                        cut: cut.clone(),
                        class: *class,
                        reason: reason.clone(),
                        tries: *tries,
                        started: None,
                        at_ms: event.at_ms,
                        seq: event.seq,
                    });
                }
            }
            EventKind::Backup {
                task,
                from_agent,
                from_model,
                to_agent,
                to_model,
                cut,
                class,
                reason,
                started,
                ..
            } => {
                if let Some(entry) = self.task_mut(task) {
                    entry.fallbacks.push(FallbackRecord {
                        action: FallbackAction::Backup,
                        agent: from_agent.clone(),
                        model: from_model.clone(),
                        to_agent: Some(to_agent.clone()),
                        to_model: to_model.clone(),
                        cut: cut.clone(),
                        class: *class,
                        reason: reason.clone(),
                        tries: 0,
                        started: Some(*started),
                        at_ms: event.at_ms,
                        seq: event.seq,
                    });
                }
            }
            EventKind::ProviderGaveUp {
                task,
                agent,
                cut,
                class,
                reason,
                tries,
                ..
            } => {
                if let Some(entry) = self.task_mut(task) {
                    entry.fallbacks.push(FallbackRecord {
                        action: FallbackAction::GaveUp,
                        agent: agent.clone(),
                        to_agent: None,
                        model: None,
                        to_model: None,
                        cut: cut.clone(),
                        class: *class,
                        reason: reason.clone(),
                        tries: *tries,
                        started: None,
                        at_ms: event.at_ms,
                        seq: event.seq,
                    });
                }
            }
            EventKind::Escalated {
                task,
                body,
                default_action,
            } => {
                Arc::make_mut(&mut self.escalations).push(Escalation {
                    task: task.clone(),
                    body: body.clone(),
                    default_action: default_action.clone(),
                    seq: event.seq,
                    by_agent: matches!(event.actor, Actor::Agent { .. }),
                    at_ms: event.at_ms,
                });
            }
            EventKind::TaskHold { task, held } => {
                if let Some(entry) = self.task_mut(task) {
                    entry.held = *held;
                }
            }
            EventKind::TaskModeSet { task, mode } => {
                if let Some(entry) = self.task_mut(task) {
                    entry.mode = *mode;
                }
            }
            EventKind::FindingsRecorded { task, text, .. } => {
                if let Some(entry) = self.task_mut(task) {
                    entry.findings = Some(text.clone());
                }
            }
            EventKind::NeedDismissed { need } => {
                self.dismissed_needs.insert(*need);
                if matches!(event.actor, Actor::Engine) {
                    self.retired_needs.insert(*need);
                }
            }
            EventKind::Override {
                task,
                rule,
                reason,
                attempt,
                gate,
            } => {
                // An override with an empty task is run-wide: it belongs to the
                // run, not to any one task.
                let record = OverrideRecord {
                    rule: rule.clone(),
                    reason: reason.clone(),
                    attempt: *attempt,
                    gate: gate.clone(),
                    seq: event.seq,
                };
                if task.is_empty() {
                    self.run_overrides.push(record);
                } else if let Some(entry) = self.task_mut(task) {
                    entry.overrides.push(record);
                    self.close_review_asks(task, CLOSED_OVERRIDDEN, event.seq);
                }
            }
            EventKind::Resource {
                action,
                kind,
                name,
                task,
            } => {
                let key = (*kind, name.clone());
                match action {
                    // A repeat of a live resource's creation keeps the record
                    // it has, first sequence included.
                    ResourceAction::Created
                        if self.resources.get(&key).is_some_and(|record| {
                            record.status == ResourceStatus::Live && record.task == *task
                        }) => {}
                    ResourceAction::Created => {
                        Arc::make_mut(&mut self.resources).insert(
                            key,
                            ResourceRecord {
                                task: task.clone(),
                                status: ResourceStatus::Live,
                                created_seq: event.seq,
                            },
                        );
                    }
                    ResourceAction::Archived => {
                        if let Some(record) = Arc::make_mut(&mut self.resources).get_mut(&key) {
                            record.status = ResourceStatus::Archived;
                        }
                    }
                    ResourceAction::Removed => {
                        if let Some(record) = Arc::make_mut(&mut self.resources).get_mut(&key) {
                            record.status = ResourceStatus::Removed;
                        }
                    }
                }
            }
            EventKind::FullGate { head, passed, .. } => {
                self.last_full_gate = Some((head.clone(), *passed, event.seq));
            }
            EventKind::PrOpened { number, url, head } => {
                // Refreshing the body is not a new approval. The sha it names
                // is what counts, and landing honours it only while that sha
                // is still the integration head.
                let approved_head = self.pr.as_ref().and_then(|pr| pr.approved_head.clone());
                self.pr = Some(PrInfo {
                    number: *number,
                    url: url.clone(),
                    head: head.clone(),
                    approved_head,
                    merged: false,
                });
            }
            EventKind::PrMerged { number, head } => {
                self.pr = Some(PrInfo {
                    number: *number,
                    url: self
                        .pr
                        .as_ref()
                        .map(|pr| pr.url.clone())
                        .unwrap_or_default(),
                    head: head.clone(),
                    approved_head: self.pr.as_ref().and_then(|pr| pr.approved_head.clone()),
                    merged: true,
                });
            }
            EventKind::Approved { head_sha, .. } => {
                if let Some(pr) = self.pr.as_mut() {
                    pr.approved_head = Some(head_sha.clone());
                }
            }
            EventKind::TaskPrOpened {
                task,
                number,
                url,
                head,
            } => {
                // Refreshing the body is not a new approval, exactly as for the
                // run's pull request: the approval names one head, and landing
                // honours it only while that head is still the tip.
                if let Some(entry) = self.task_mut(task) {
                    let approved_head = entry
                        .pr
                        .as_ref()
                        .and_then(|pr| pr.approved_head.clone())
                        .or_else(|| entry.approved_head.clone());
                    entry.approved_head = approved_head.clone();
                    entry.pr = Some(PrInfo {
                        number: *number,
                        url: url.clone(),
                        head: head.clone(),
                        approved_head,
                        merged: false,
                    });
                }
            }
            EventKind::TaskPrClosed { task, number } => {
                self.close_checks_stuck_asks(task, CLOSED_CHECKS_GONE, event.seq);
                // A closed pull request is no pull request for the task; an
                // approval stays on the task (it names a commit, not a pull
                // request) and is honoured only at that commit.
                if let Some(entry) = self.task_mut(task)
                    && entry
                        .pr
                        .as_ref()
                        .is_some_and(|pr| pr.number == *number && !pr.merged)
                {
                    entry.pr = None;
                }
            }
            EventKind::TaskApproved {
                task,
                number,
                head_sha,
            } => {
                let kept = self.tasks.get(task).is_some_and(|entry| {
                    entry
                        .approved_head
                        .as_deref()
                        .is_some_and(|approved| crate::tick::same_commit(approved, head_sha))
                }) && self.accepted_at.contains_key(task);
                if !kept && self.tasks.contains_key(task) {
                    self.accepted_at.insert(task.clone(), event.seq);
                }
                if let Some(entry) = self.task_mut(task) {
                    // A local landing has no pull request: the task itself
                    // carries the approval, and a forge landing reads the same
                    // value from its pull request.
                    entry.approved_head = Some(head_sha.clone());
                    if let Some(pr) = entry.pr.as_mut()
                        && pr.number == *number
                    {
                        pr.approved_head = Some(head_sha.clone());
                    }
                }
            }
            EventKind::TaskLanded {
                task,
                number,
                head,
                outcome,
                ..
            } => {
                // A landing that merged something, and one that found nothing of
                // its own to merge, both settle the task: it is done. The
                // second keeps the head it looked at in `nothing_to_merge`,
                // which is what a board reads to say "done, nothing to merge".
                if self.tasks.contains_key(task) {
                    self.close_task_cards(task, CLOSED_LANDED, event.seq);
                }
                if let Some(entry) = self.task_mut(task) {
                    match outcome {
                        crate::event::LandOutcome::Merged
                        | crate::event::LandOutcome::AlreadyMerged
                        | crate::event::LandOutcome::SquashMerged => {
                            entry.status = TaskStatus::Integrated;
                            if let (Some(pr), Some(number)) = (entry.pr.as_mut(), number)
                                && pr.number == *number
                            {
                                pr.merged = true;
                            }
                        }
                        crate::event::LandOutcome::NothingToMerge => {
                            entry.status = TaskStatus::Integrated;
                            entry.nothing_to_merge = Some(head.clone());
                        }
                    }
                }
            }
            EventKind::OrchestratorLaunched {
                title,
                pane,
                process_group,
            } => {
                self.orchestrator = Some(OrchestratorInfo {
                    title: title.clone(),
                    pane: pane.clone(),
                    process_group: *process_group,
                });
            }
            EventKind::WatchLaunched {
                pane,
                process_group,
            } => {
                self.watch = Some(WatchInfo {
                    pane: pane.clone(),
                    process_group: *process_group,
                });
            }
            EventKind::GateBaselined { entries, .. } => {
                for entry in entries {
                    self.gate_baselines.upsert(entry.clone());
                }
                self.gate_baselines.stale = false;
            }
            EventKind::OrchestratorNotified { up_to_seq } => {
                self.notified_up_to_seq = Some(*up_to_seq);
            }
            EventKind::BaseSynced { base_sha, int_sha } => {
                self.last_sync = Some((base_sha.clone(), int_sha.clone(), event.seq));
                // The base moved: the baselines describe the old one until a
                // `GateBaselined` follows.
                self.gate_baselines.stale = true;
            }
            // A warning to a live worker: the log is its record, nothing folds.
            EventKind::BaseClashWarned { .. } => {}
            EventKind::RunPaused => self.paused = true,
            EventKind::RunResumed => self.paused = false,
            EventKind::RunFinished { abandoned } => {
                self.finished = true;
                self.abandoned = abandoned.clone();
            }
            EventKind::Unknown { name } => {
                self.skipped.push((event.seq, name.clone()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Actor;
    use crate::event::LandOutcome;
    use crate::event::ResourceAction;

    /// An event with `kind` at position `seq`.
    fn ev(seq: u64, kind: EventKind) -> Event {
        Event {
            seq,
            at_ms: seq * 1000,
            actor: Actor::Human,
            kind,
        }
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn a_task_remembers_when_it_was_added_and_last_touched_by_something_real() {
        let mut events = log("a", "some-rule");
        // The engine's notes about the task do not count as a touch.
        events.push(ev(
            40,
            EventKind::Escalated {
                task: Some("a".to_string()),
                body: "agent gone".to_string(),
                default_action: "wait".to_string(),
            },
        ));
        events.push(ev(
            50,
            EventKind::TaskStatus {
                task: "a".to_string(),
                message: "Waiting: src/a is in use".to_string(),
                progress: None,
            },
        ));
        let state = RunState::fold(&events).expect("folds");
        let task = &state.tasks["a"];
        assert_eq!(task.added_at_ms, 2_000);
        assert_eq!(
            task.touched_at_ms, 3_000,
            "the override at seq 3 was the last real event"
        );
    }

    /// A started run, a task `a`, and an override of `rule` on `task`
    /// (run-wide when `task` is empty).
    fn log(task: &str, rule: &str) -> Vec<Event> {
        vec![
            ev(
                1,
                EventKind::RunStarted {
                    run_id: "r1".to_string(),
                    repo: "/repo".to_string(),
                    base_branch: "main".to_string(),
                    integration_branch: "integration/m1".to_string(),
                },
            ),
            ev(
                2,
                EventKind::TaskAdded {
                    task: "a".to_string(),
                    title: "task a".to_string(),
                    scope: vec!["src/a".to_string()],
                    acceptance: vec!["it works".to_string()],
                    tags: Vec::new(),
                    skills: Vec::new(),
                    deps: Vec::new(),
                },
            ),
            ev(
                3,
                EventKind::Override {
                    task: task.to_string(),
                    rule: rule.to_string(),
                    reason: "shipping anyway".to_string(),
                    attempt: None,
                    gate: None,
                },
            ),
        ]
    }

    fn spawned(seq: u64, attempt: u32) -> Event {
        ev(
            seq,
            EventKind::Spawned {
                task: "a".to_string(),
                attempt,
                agent: "w1".to_string(),
                model: None,
                worktree: "/wt/a".to_string(),
                branch: "shprd/r1/a".to_string(),
            },
        )
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn an_ask_raised_before_any_attempt_belongs_to_the_first_one() {
        let mut events = log("", "no_main_push");
        events.truncate(2);
        events.push(ev(
            3,
            EventKind::AskRaised {
                task: "a".to_string(),
                ask: "plan-1".to_string(),
                ask_kind: AskKind::Plan,
                text: "Plan to approve".to_string(),
                options: Vec::new(),
                created_at_ms: 3000,
                expires_at_ms: None,
            },
        ));
        events.push(spawned(4, 1));
        let state = RunState::fold(&events).expect("folds");
        let ask = state.asks.values().next().expect("the ask");
        assert!(!ask.is_retired_by_newer_attempt(state.tasks.get("a").expect("a")));
        events.push(ev(
            5,
            EventKind::TaskStopped {
                task: "a".to_string(),
                attempt: 1,
            },
        ));
        events.push(spawned(6, 2));
        let state = RunState::fold(&events).expect("folds");
        let ask = state.asks.values().next().expect("the ask");
        assert!(ask.is_retired_by_newer_attempt(state.tasks.get("a").expect("a")));
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn a_new_attempt_retires_the_asks_the_old_one_left_open() {
        let raised = ev(
            4,
            EventKind::AskRaised {
                task: "a".to_string(),
                ask: "plan-1".to_string(),
                ask_kind: AskKind::Plan,
                text: "Plan to approve".to_string(),
                options: Vec::new(),
                created_at_ms: 4000,
                expires_at_ms: None,
            },
        );
        let mut events = log("", "no_main_push");
        events.truncate(2);
        events.push(spawned(3, 1));
        events.push(raised);
        let state = RunState::fold(&events).expect("folds");
        let task = state.tasks.get("a").expect("a");
        let ask = state.asks.values().next().expect("the ask");
        assert!(
            !ask.is_retired_by_newer_attempt(task),
            "the attempt that raised it is still the newest"
        );
        events.push(ev(
            5,
            EventKind::TaskStopped {
                task: "a".to_string(),
                attempt: 1,
            },
        ));
        events.push(spawned(6, 2));
        let state = RunState::fold(&events).expect("folds");
        let task = state.tasks.get("a").expect("a");
        let ask = state.asks.values().next().expect("the ask");
        assert!(ask.is_retired_by_newer_attempt(task));
    }

    #[test]
    fn a_run_wide_override_lands_on_the_run() {
        let folded = RunState::fold(&log("", "no_main_push"));
        let state = match folded {
            Ok(state) => state,
            Err(err) => panic!("a run-wide override must fold: {err}"),
        };
        assert_eq!(state.run_overrides.len(), 1, "{state:?}");
        assert_eq!(state.run_overrides[0].rule, "no_main_push");
        assert_eq!(state.run_overrides[0].reason, "shipping anyway");
        assert_eq!(state.run_overrides[0].seq, 3);
        let task = match state.tasks.get("a") {
            Some(task) => task,
            None => panic!("task a must exist"),
        };
        assert!(task.overrides.is_empty(), "{task:?}");
    }

    #[test]
    fn a_task_override_still_lands_on_the_task() {
        let folded = RunState::fold(&log("a", "integrate_after_failed_gate"));
        let state = match folded {
            Ok(state) => state,
            Err(err) => panic!("a task override must fold: {err}"),
        };
        assert!(state.run_overrides.is_empty(), "{state:?}");
        let task = match state.tasks.get("a") {
            Some(task) => task,
            None => panic!("task a must exist"),
        };
        assert_eq!(task.overrides.len(), 1, "{task:?}");
        assert_eq!(task.overrides[0].rule, "integrate_after_failed_gate");
        assert_eq!(task.overrides[0].seq, 3);
    }

    /// A resource event on `name`.
    fn resource(seq: u64, action: ResourceAction, name: &str) -> Event {
        ev(
            seq,
            EventKind::Resource {
                action,
                kind: ResourceKind::Worktree,
                name: name.to_string(),
                task: Some("a".to_string()),
            },
        )
    }

    /// A run `a` with one task and the given extra events, folded.
    fn fold_extra(extra: Vec<Event>) -> Result<RunState, RuleError> {
        let mut events = log("a", "no_main_push");
        events.truncate(2);
        events.extend(extra);
        RunState::fold(&events)
    }

    #[test]
    fn the_fallback_ladder_records_its_three_actions_on_the_task() {
        let state = match fold_extra(vec![
            ev(
                3,
                EventKind::Nudged {
                    task: "a".to_string(),
                    attempt: 1,
                    agent: "claude".to_string(),
                    cut: "cut-1".to_string(),
                    class: ProviderClass::Overloaded,
                    reason: "Provider overloaded".to_string(),
                    tries: 1,
                },
            ),
            ev(
                4,
                EventKind::Backup {
                    task: "a".to_string(),
                    attempt: 1,
                    from_agent: "claude".to_string(),
                    from_model: None,
                    to_agent: "codex".to_string(),
                    to_model: None,
                    cut: "cut-2".to_string(),
                    class: ProviderClass::Quota,
                    reason: "Out of allowance".to_string(),
                    worktree: "/tmp/wt".to_string(),
                    branch: "feature/a".to_string(),
                    started: true,
                },
            ),
            ev(
                5,
                EventKind::ProviderGaveUp {
                    task: "a".to_string(),
                    attempt: 1,
                    agent: "codex".to_string(),
                    cut: "cut-3".to_string(),
                    class: ProviderClass::Other,
                    reason: "Provider error".to_string(),
                    tries: 1,
                },
            ),
        ]) {
            Ok(state) => state,
            Err(err) => panic!("the ladder events must fold: {err}"),
        };
        let records = &state.tasks["a"].fallbacks;
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].action, FallbackAction::Nudged);
        assert_eq!(records[0].agent, "claude");
        assert_eq!(records[0].cut, "cut-1");
        assert_eq!(records[1].action, FallbackAction::Backup);
        assert_eq!(records[1].to_agent.as_deref(), Some("codex"));
        assert_eq!(records[1].started, Some(true));
        assert_eq!(records[2].action, FallbackAction::GaveUp);
        assert_eq!(records[2].reason, "Provider error");
    }

    #[test]
    fn a_task_gets_one_handover_per_line() {
        let backup_with = |seq: u64, from: &str, to: &str, started: bool| {
            ev(
                seq,
                EventKind::Backup {
                    task: "a".to_string(),
                    attempt: 1,
                    from_agent: from.to_string(),
                    from_model: None,
                    to_agent: to.to_string(),
                    to_model: None,
                    cut: "cut-2".to_string(),
                    class: ProviderClass::Quota,
                    reason: "Out of allowance".to_string(),
                    worktree: "/tmp/wt".to_string(),
                    branch: "feature/a".to_string(),
                    started,
                },
            )
        };
        let backup = |seq: u64, from: &str, to: &str| backup_with(seq, from, to, true);
        // A handover that never started leaves the line free: the next one from
        // the same program is allowed.
        assert!(
            fold_extra(vec![
                backup_with(3, "claude", "codex", false),
                backup(4, "claude", "pi")
            ])
            .is_ok()
        );
        // The next line's handover is allowed.
        assert!(fold_extra(vec![backup(3, "claude", "codex"), backup(4, "codex", "pi")]).is_ok());
        // A second one from the same line is not.
        let folded = fold_extra(vec![
            backup(3, "claude", "codex"),
            backup(4, "claude", "pi"),
        ]);
        assert!(matches!(
            folded,
            Err(RuleError::TaskAlreadyBackedUp { ref task }) if task == "a"
        ));
    }

    #[test]
    fn a_resource_can_be_created_removed_and_created_again() {
        let state = match fold_extra(vec![
            resource(3, ResourceAction::Created, "wt/a"),
            resource(4, ResourceAction::Removed, "wt/a"),
            resource(5, ResourceAction::Created, "wt/a"),
        ]) {
            Ok(state) => state,
            Err(err) => panic!("create, remove, re-create must fold: {err}"),
        };
        let key = (ResourceKind::Worktree, "wt/a".to_string());
        let record = match state.resources.get(&key) {
            Some(record) => record,
            None => panic!("the resource must be in the ledger: {state:?}"),
        };
        assert_eq!(record.status, ResourceStatus::Live);
        assert_eq!(
            record.created_seq, 5,
            "the record tracks the newest creation"
        );
        assert_eq!(record.task.as_deref(), Some("a"));
    }

    #[test]
    fn removing_an_unknown_resource_is_refused() {
        let state = match fold_extra(vec![resource(3, ResourceAction::Created, "wt/a")]) {
            Ok(state) => state,
            Err(err) => panic!("one resource must fold: {err}"),
        };
        assert!(matches!(
            state.check(
                &EventKind::Resource {
                    action: ResourceAction::Removed,
                    kind: ResourceKind::Worktree,
                    name: "wt/other".to_string(),
                    task: None,
                },
                4_000,
            ),
            Err(RuleError::ResourceUnknown { .. })
        ));
    }

    #[test]
    fn archiving_then_removing_a_resource_is_allowed() {
        let state = match fold_extra(vec![
            resource(3, ResourceAction::Created, "wt/a"),
            resource(4, ResourceAction::Archived, "wt/a"),
        ]) {
            Ok(state) => state,
            Err(err) => panic!("archive must fold: {err}"),
        };
        let key = (ResourceKind::Worktree, "wt/a".to_string());
        assert_eq!(
            state.resources.get(&key).map(|record| record.status),
            Some(ResourceStatus::Archived)
        );
        assert!(
            state
                .check(&resource(5, ResourceAction::Removed, "wt/a").kind, 5_000)
                .is_ok()
        );
    }

    #[test]
    fn creating_a_resource_after_the_run_finished_is_refused() {
        let state = match fold_extra(vec![ev(
            3,
            EventKind::RunFinished {
                abandoned: Vec::new(),
            },
        )]) {
            Ok(state) => state,
            Err(err) => panic!("finishing must fold: {err}"),
        };
        assert!(matches!(
            state.check(&resource(4, ResourceAction::Created, "wt/a").kind, 4_000),
            Err(RuleError::RunFinished)
        ));
    }

    #[test]
    fn a_run_finished_logged_before_abandonment_still_folds() {
        // `abandoned` arrived with `--abandon`. An old log's last event carries
        // no such field, so it must fold as a run that abandoned nothing
        // instead of failing to parse.
        let text = r#"{"seq":3,"at_ms":5,"actor":{"type":"engine"},"kind":"run_finished"}"#;
        let event: Event = serde_json::from_str(text).unwrap_or_else(|err| panic!("{err}"));
        let state = fold_extra(vec![event]).unwrap_or_else(|err| panic!("{err}"));
        assert!(state.finished);
        assert!(state.abandoned.is_empty());
    }

    #[test]
    fn removing_a_resource_after_the_run_finished_is_allowed() {
        let state = match fold_extra(vec![
            resource(3, ResourceAction::Created, "wt/a"),
            ev(
                4,
                EventKind::RunFinished {
                    abandoned: Vec::new(),
                },
            ),
        ]) {
            Ok(state) => state,
            Err(err) => panic!("a finished run must keep its ledger: {err}"),
        };
        assert!(
            state
                .check(&resource(5, ResourceAction::Removed, "wt/a").kind, 5_000)
                .is_ok(),
            "the janitor must be able to clean up a finished run"
        );
        assert!(matches!(
            state.check(&resource(6, ResourceAction::Archived, "wt/a").kind, 6_000),
            Ok(())
        ));
    }

    #[test]
    fn the_newest_full_gate_is_the_one_kept() {
        let failed = ev(
            3,
            EventKind::FullGate {
                head: "aaa111".to_string(),
                passed: false,
                steps: Vec::new(),
            },
        );
        let passed = ev(
            4,
            EventKind::FullGate {
                head: "bbb222".to_string(),
                passed: true,
                steps: Vec::new(),
            },
        );
        let state = match fold_extra(vec![failed, passed]) {
            Ok(state) => state,
            Err(err) => panic!("two full gates must fold: {err}"),
        };
        assert_eq!(
            state.last_full_gate,
            Some(("bbb222".to_string(), true, 4)),
            "the later event wins"
        );
    }

    #[test]
    fn a_synced_base_makes_the_baselines_stale_until_they_are_recorded_again() {
        let baselined = |seq| {
            ev(
                seq,
                EventKind::GateBaselined {
                    base_sha: "aaa111".to_string(),
                    entries: Vec::new(),
                },
            )
        };
        let synced = ev(
            4,
            EventKind::BaseSynced {
                base_sha: "aaa111".to_string(),
                int_sha: "bbb222".to_string(),
            },
        );
        let fresh = match fold_extra(vec![baselined(3)]) {
            Ok(state) => state,
            Err(err) => panic!("must fold: {err}"),
        };
        assert!(!fresh.gate_baselines.stale);
        // The base moved and no baseline followed (the re-baseline failed).
        let stale = match fold_extra(vec![baselined(3), synced.clone()]) {
            Ok(state) => state,
            Err(err) => panic!("must fold: {err}"),
        };
        assert!(stale.gate_baselines.stale, "fail closed after a moved base");
        // A baseline recorded after the sync makes them current again.
        let again = match fold_extra(vec![baselined(3), synced, baselined(5)]) {
            Ok(state) => state,
            Err(err) => panic!("must fold: {err}"),
        };
        assert!(!again.gate_baselines.stale);
    }

    #[test]
    fn the_newest_base_sync_is_the_one_kept() {
        let first = ev(
            3,
            EventKind::BaseSynced {
                base_sha: "aaa111".to_string(),
                int_sha: "bbb222".to_string(),
            },
        );
        let second = ev(
            4,
            EventKind::BaseSynced {
                base_sha: "ccc333".to_string(),
                int_sha: "ddd444".to_string(),
            },
        );
        let state = match fold_extra(vec![first, second]) {
            Ok(state) => state,
            Err(err) => panic!("two base syncs must fold: {err}"),
        };
        assert_eq!(
            state.last_sync,
            Some(("ccc333".to_string(), "ddd444".to_string(), 4)),
            "the later event wins"
        );
    }

    #[test]
    fn a_pull_request_is_opened_then_merged() {
        let state = match fold_extra(vec![
            ev(
                3,
                EventKind::PrOpened {
                    number: 7,
                    url: "https://example.invalid/pr/7".to_string(),
                    head: "shprd/r1/int".to_string(),
                },
            ),
            ev(
                4,
                EventKind::PrMerged {
                    number: 7,
                    head: "bbb222".to_string(),
                },
            ),
        ]) {
            Ok(state) => state,
            Err(err) => panic!("open then merge must fold: {err}"),
        };
        assert_eq!(
            state.pr,
            Some(PrInfo {
                number: 7,
                url: "https://example.invalid/pr/7".to_string(),
                head: "bbb222".to_string(),
                approved_head: None,
                merged: true,
            }),
            "the merge keeps the url and records the merged head"
        );
    }

    #[test]
    fn an_orchestrator_launch_records_its_process_group() {
        let state = match fold_extra(vec![ev(
            3,
            EventKind::OrchestratorLaunched {
                title: "★ claude·orchestrator".to_string(),
                pane: "w1:p2".to_string(),
                process_group: 88158,
            },
        )]) {
            Ok(state) => state,
            Err(err) => panic!("a launch must fold: {err}"),
        };
        assert_eq!(
            state.orchestrator,
            Some(OrchestratorInfo {
                title: "★ claude·orchestrator".to_string(),
                pane: "w1:p2".to_string(),
                process_group: 88158,
            })
        );
    }

    /// A `PrOpened` for pull request 7 at seq 3.
    fn opened(seq: u64) -> Event {
        ev(
            seq,
            EventKind::PrOpened {
                number: 7,
                url: "https://example.invalid/pr/7".to_string(),
                head: "shprd/r1/int".to_string(),
            },
        )
    }

    #[test]
    fn an_approval_records_the_head_it_named() {
        let state = match fold_extra(vec![
            opened(3),
            ev(
                4,
                EventKind::Approved {
                    number: 7,
                    head_sha: "bbb222".to_string(),
                },
            ),
        ]) {
            Ok(state) => state,
            Err(err) => panic!("open then approve must fold: {err}"),
        };
        let pr = match state.pr {
            Some(pr) => pr,
            None => panic!("the pull request must be in the state"),
        };
        assert_eq!(pr.approved_head, Some("bbb222".to_string()));
        assert!(!pr.merged, "an approval merges nothing by itself");
    }

    #[test]
    fn an_approval_without_an_opened_pull_request_is_refused() {
        let state = match fold_extra(vec![]) {
            Ok(state) => state,
            Err(err) => panic!("the bare run must fold: {err}"),
        };
        let kind = EventKind::Approved {
            number: 7,
            head_sha: "bbb222".to_string(),
        };
        assert!(matches!(
            state.check(&kind, 3_000),
            Err(RuleError::UnopenedPullRequest { number: 7 })
        ));
    }

    #[test]
    fn an_approval_of_a_merged_pull_request_is_refused() {
        let state = match fold_extra(vec![
            opened(3),
            ev(
                4,
                EventKind::PrMerged {
                    number: 7,
                    head: "bbb222".to_string(),
                },
            ),
        ]) {
            Ok(state) => state,
            Err(err) => panic!("open then merge must fold: {err}"),
        };
        let kind = EventKind::Approved {
            number: 7,
            head_sha: "bbb222".to_string(),
        };
        assert!(matches!(
            state.check(&kind, 5_000),
            Err(RuleError::MergedPullRequest { number: 7 })
        ));
    }

    #[test]
    fn an_orchestrator_cannot_approve() {
        let mut events = log("a", "no_main_push");
        events.truncate(2);
        events.push(opened(3));
        events.push(Event {
            seq: 4,
            at_ms: 4_000,
            actor: Actor::Orchestrator,
            kind: EventKind::Approved {
                number: 7,
                head_sha: "bbb222".to_string(),
            },
        });
        assert!(matches!(
            RunState::fold(&events),
            Err(RuleError::NotHuman {
                actor: Actor::Orchestrator
            })
        ));
    }

    #[test]
    fn a_closed_task_pull_request_is_no_longer_read_as_open() {
        let opened = ev(
            3,
            EventKind::TaskPrOpened {
                task: "a".to_string(),
                number: 12,
                url: "https://example.invalid/pull/12".to_string(),
                head: "shprd/r1/a".to_string(),
            },
        );
        let closed = |seq, number| {
            ev(
                seq,
                EventKind::TaskPrClosed {
                    task: "a".to_string(),
                    number,
                },
            )
        };
        // Closing another number leaves this one as it was.
        let state =
            fold_extra(vec![opened.clone(), closed(4, 99)]).unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(state.tasks["a"].pr.as_ref().map(|pr| pr.number), Some(12));
        let state = fold_extra(vec![opened, closed(4, 12)]).unwrap_or_else(|err| panic!("{err}"));
        assert!(state.tasks["a"].pr.is_none());
    }

    #[test]
    fn a_task_pull_request_and_its_outcome_fold_onto_the_task() {
        let state = match fold_extra(vec![
            ev(
                3,
                EventKind::TaskPrOpened {
                    task: "a".to_string(),
                    number: 12,
                    url: "https://example.invalid/pull/12".to_string(),
                    head: "shprd/r1/a".to_string(),
                },
            ),
            ev(
                4,
                EventKind::TaskApproved {
                    task: "a".to_string(),
                    number: 12,
                    head_sha: "bbb222".to_string(),
                },
            ),
            ev(
                5,
                EventKind::TaskLanded {
                    task: "a".to_string(),
                    base: "main".to_string(),
                    head: "bbb222".to_string(),
                    number: Some(12),
                    outcome: LandOutcome::Merged,
                },
            ),
        ]) {
            Ok(state) => state,
            Err(err) => panic!("open, approve then land must fold: {err}"),
        };
        let task = match state.tasks.get("a") {
            Some(task) => task,
            None => panic!("task a must exist"),
        };
        assert_eq!(task.status, TaskStatus::Integrated);
        let pr = match &task.pr {
            Some(pr) => pr,
            None => panic!("the pull request must be in the state"),
        };
        assert_eq!(pr.number, 12);
        assert_eq!(pr.approved_head, Some("bbb222".to_string()));
        assert!(pr.merged, "a merged landing marks the pull request merged");
    }

    fn raise(seq: u64, id: &str) -> Event {
        ev(
            seq,
            EventKind::AskRaised {
                task: "a".to_string(),
                ask: id.to_string(),
                ask_kind: crate::ask::AskKind::Question,
                text: "what now?".to_string(),
                options: Vec::new(),
                created_at_ms: seq * 1000,
                expires_at_ms: None,
            },
        )
    }

    /// A raise of `kind` by `actor`.
    fn raise_as(seq: u64, id: &str, actor: Actor, kind: crate::ask::AskKind) -> Event {
        let mut event = raise(seq, id);
        event.actor = actor;
        if let EventKind::AskRaised { ask_kind, .. } = &mut event.kind {
            *ask_kind = kind;
        }
        event
    }

    fn worker() -> Actor {
        Actor::Agent {
            id: "claude".to_string(),
        }
    }

    fn escalated(seq: u64, id: &str, actor: Actor) -> Event {
        let mut event = ev(
            seq,
            EventKind::AskEscalated {
                task: "a".to_string(),
                ask: id.to_string(),
            },
        );
        event.actor = actor;
        event
    }

    fn answered(seq: u64, id: &str, actor: Actor) -> Event {
        let mut event = ev(
            seq,
            EventKind::AskAnswered {
                task: "a".to_string(),
                ask: id.to_string(),
                answer: "go on".to_string(),
            },
        );
        event.actor = actor;
        event
    }

    /// A worker's question or plan waits on the coordinator; a permission, and
    /// anything the engine or a person raised, is the person's.
    #[test]
    #[allow(clippy::expect_used)]
    fn a_workers_question_waits_on_the_coordinator_and_a_permission_on_the_person() {
        use crate::ask::AskKind;
        let state = fold_extra(vec![
            raise_as(3, "q", worker(), AskKind::Question),
            raise_as(4, "p", worker(), AskKind::Plan),
            raise_as(5, "x", worker(), AskKind::Permission),
            raise_as(6, "e", Actor::Engine, AskKind::Question),
        ])
        .expect("folds");
        assert!(state.awaits_coordinator("a", "q"));
        assert!(state.awaits_coordinator("a", "p"));
        assert!(
            !state.awaits_coordinator("a", "x"),
            "a permission is the person's"
        );
        assert!(
            !state.awaits_coordinator("a", "e"),
            "an engine card is the person's"
        );
    }

    /// The coordinator's answer closes the ask and is remembered as its own;
    /// an escalation hands the ask to the person, whose answer is theirs.
    #[test]
    #[allow(clippy::expect_used)]
    fn the_coordinator_answers_or_escalates_a_workers_question() {
        use crate::ask::AskKind;
        let state = fold_extra(vec![
            raise_as(3, "q", worker(), AskKind::Question),
            answered(4, "q", Actor::Orchestrator),
            raise_as(5, "r", worker(), AskKind::Question),
            escalated(6, "r", Actor::Orchestrator),
            answered(7, "r", Actor::Human),
        ])
        .expect("folds");
        assert_eq!(answer_of(&state, "q").as_deref(), Some("go on"));
        assert!(state.answered_by_coordinator("a", "q"));
        assert!(!state.awaits_coordinator("a", "q"));
        assert!(
            !state.awaits_coordinator("a", "r"),
            "escalated to the person"
        );
        assert!(
            !state.answered_by_coordinator("a", "r"),
            "the person answered it"
        );
        assert_eq!(answer_of(&state, "r").as_deref(), Some("go on"));
    }

    /// The coordinator's answer is refused for a permission card, a question
    /// already passed to the person and an engine card; the refusal names the
    /// button the person presses. The person's own answer is still accepted.
    #[test]
    #[allow(clippy::expect_used)]
    fn the_coordinator_does_not_answer_the_persons_cards() {
        use crate::ask::AskKind;
        let mut engine_raise = raise_as(6, "checks-stuck-abc-1", Actor::Engine, AskKind::Question);
        if let EventKind::AskRaised { options, .. } = &mut engine_raise.kind {
            *options = vec!["land anyway".to_string(), "keep waiting".to_string()];
        }
        let state = fold_extra(vec![
            raise_as(3, "perm", worker(), AskKind::Permission),
            raise_as(4, "esc", worker(), AskKind::Question),
            escalated(5, "esc", Actor::Orchestrator),
            engine_raise,
            raise_as(7, "ok", worker(), AskKind::Question),
        ])
        .expect("folds");
        let answer = |ask: &str, text: &str| EventKind::AskAnswered {
            task: "a".to_string(),
            ask: ask.to_string(),
            answer: text.to_string(),
        };
        for (ask, text) in [
            ("perm", "go on"),
            ("esc", "go on"),
            ("checks-stuck-abc-1", "land anyway"),
        ] {
            let err = state
                .check_as(&Actor::Orchestrator, &answer(ask, text), 9_000)
                .expect_err("the coordinator may not answer it");
            assert!(matches!(err, RuleError::PersonsCard { .. }), "{ask}: {err}");
            assert!(err.to_string().contains("presses"), "{err}");
        }
        let gate = state
            .check_as(
                &Actor::Orchestrator,
                &answer("checks-stuck-abc-1", "land anyway"),
                9_000,
            )
            .expect_err("refused")
            .to_string();
        assert!(gate.contains("`land anyway`") && gate.contains("releases a gate"));
        assert!(
            state
                .check_as(&Actor::Human, &answer("perm", "go on"), 9_000)
                .is_ok()
        );
        assert!(
            state
                .check_as(&Actor::Human, &answer("esc", "go on"), 9_000)
                .is_ok()
        );
        assert!(
            state
                .check_as(&Actor::Orchestrator, &answer("ok", "go on"), 9_000)
                .is_ok()
        );
        // An engine card whose answer releases no gate stays the coordinator's.
        assert!(
            state
                .check_as(
                    &Actor::Orchestrator,
                    &answer("checks-stuck-abc-1", "keep waiting"),
                    9_000
                )
                .is_ok()
        );
    }

    /// Only the coordinator passes a question on, and only while it waits there.
    #[test]
    #[allow(clippy::expect_used)]
    fn only_the_coordinator_escalates_and_only_a_waiting_question() {
        use crate::ask::AskKind;
        let base = vec![raise_as(3, "q", worker(), AskKind::Question)];
        let mut by_worker = base.clone();
        by_worker.push(escalated(4, "q", worker()));
        assert!(matches!(
            fold_extra(by_worker),
            Err(RuleError::ActorNotAllowed { .. })
        ));
        let mut twice = base.clone();
        twice.push(escalated(4, "q", Actor::Orchestrator));
        twice.push(escalated(5, "q", Actor::Orchestrator));
        assert!(matches!(
            fold_extra(twice),
            Err(RuleError::NotWithCoordinator { .. })
        ));
        let mut after_answer = base;
        after_answer.push(answered(4, "q", Actor::Orchestrator));
        after_answer.push(escalated(5, "q", Actor::Orchestrator));
        assert!(matches!(
            fold_extra(after_answer),
            Err(RuleError::AskAlreadyAnswered { .. })
        ));
    }

    fn escalate(seq: u64) -> Event {
        ev(
            seq,
            EventKind::Escalated {
                task: Some("a".to_string()),
                body: "stuck".to_string(),
                default_action: String::new(),
            },
        )
    }

    fn answer_of(state: &RunState, id: &str) -> Option<String> {
        state
            .asks
            .get(&("a".to_string(), id.to_string()))
            .and_then(|ask| ask.answer.as_ref().map(|a| a.text.clone()))
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn a_landing_closes_the_tasks_open_asks_and_escalations() {
        let state = fold_extra(vec![
            raise(3, "q-1"),
            raise(4, "review-out-1"),
            escalate(5),
            ev(
                6,
                EventKind::TaskLanded {
                    task: "a".to_string(),
                    base: "main".to_string(),
                    head: "bbb222".to_string(),
                    number: None,
                    outcome: LandOutcome::NothingToMerge,
                },
            ),
        ])
        .expect("folds");
        assert_eq!(answer_of(&state, "q-1").as_deref(), Some("task landed"));
        assert_eq!(
            answer_of(&state, "review-out-1").as_deref(),
            Some("task landed")
        );
        assert!(state.dismissed_needs.contains(&5));
        assert_eq!(
            state.closed_needs.get(&5).map(String::as_str),
            Some("task landed")
        );
    }

    /// SHP-87's log: a stuck-review ask and a crash card, a restarted review,
    /// then a pass. Neither card stays open and the task reads passed.
    #[test]
    #[allow(clippy::expect_used)]
    fn a_passing_review_closes_the_stuck_ask_and_the_crash_card() {
        let crash = format!(
            "{}a attempt 1 (tab t1), retry? Last output:\nboom",
            crate::review::REVIEWER_CRASH_PREFIX
        );
        let handed_in = ev(
            4,
            EventKind::Reported {
                task: "a".to_string(),
                attempt: 1,
                status: ReportStatus::Completed,
                summary: "done".to_string(),
                tests: Vec::new(),
                checks: vec![CheckReport {
                    gate: "tests".to_string(),
                    command: "cargo test".to_string(),
                    exit_code: Some(0),
                    output_tail: String::new(),
                    pre_existing: None,
                }],
                changed_paths: Vec::new(),
                commit: None,
                skills_used: Vec::new(),
                proofs: Vec::new(),
            },
        );
        let state = fold_extra(vec![
            spawned(3, 1),
            handed_in,
            raise(5, "review-stuck-2-1"),
            ev(
                6,
                EventKind::Escalated {
                    task: Some("a".to_string()),
                    body: crash,
                    default_action: "wait for the person".to_string(),
                },
            ),
            escalate(7),
            ev(
                8,
                EventKind::ReviewRequested {
                    task: "a".to_string(),
                    attempt: 1,
                    reviewer: "codex".to_string(),
                    degraded: false,
                    note: None,
                    head: None,
                },
            ),
            ev(
                9,
                EventKind::GatePassed {
                    task: "a".to_string(),
                    attempt: 1,
                    gate: crate::gate::REVIEW_GATE.to_string(),
                    findings: Vec::new(),
                    source: None,
                },
            ),
        ])
        .expect("folds");
        assert_eq!(
            answer_of(&state, "review-stuck-2-1").as_deref(),
            Some("reviewed")
        );
        assert!(state.dismissed_needs.contains(&6), "the crash card closes");
        assert!(
            !state.dismissed_needs.contains(&7),
            "an unrelated escalation stays"
        );
        assert_eq!(
            state.tasks.get("a").map(|t| t.status),
            Some(TaskStatus::Passed)
        );
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn a_reopen_closes_the_proposal_card_that_asked_for_it_and_marks_the_attempt() {
        let handed_in = |seq| {
            ev(
                seq,
                EventKind::Reported {
                    task: "a".to_string(),
                    attempt: 1,
                    status: ReportStatus::Completed,
                    summary: "done".to_string(),
                    tests: Vec::new(),
                    checks: vec![CheckReport {
                        gate: "tests".to_string(),
                        command: "cargo test".to_string(),
                        exit_code: Some(0),
                        output_tail: String::new(),
                        pre_existing: None,
                    }],
                    changed_paths: Vec::new(),
                    commit: None,
                    skills_used: Vec::new(),
                    proofs: Vec::new(),
                },
            )
        };
        let reopen = |seq| {
            ev(
                seq,
                EventKind::TaskReopened {
                    task: "a".to_string(),
                    attempt: 1,
                },
            )
        };
        let state = fold_extra(vec![
            spawned(3, 1),
            raise(4, "propose-reopen-1"),
            raise(5, "propose-drop-1"),
            handed_in(6),
            reopen(7),
        ])
        .expect("folds");
        let answer = |id: &str| {
            state
                .asks
                .get(&("a".to_string(), id.to_string()))
                .and_then(|ask| ask.answer.as_ref())
                .map(|answer| answer.text.clone())
        };
        assert_eq!(
            answer("propose-reopen-1").as_deref(),
            Some(CLOSED_REOPENED),
            "the card that asked for the reopen is closed"
        );
        assert_eq!(answer("propose-drop-1"), None, "another verb's card stays");
        let task = state.tasks.get("a").expect("a");
        assert!(task.latest_attempt().expect("attempt").reopened);
        // A new attempt is not a reopened one.
        let state = fold_extra(vec![
            spawned(3, 1),
            handed_in(4),
            reopen(5),
            ev(
                6,
                EventKind::TaskStopped {
                    task: "a".to_string(),
                    attempt: 1,
                },
            ),
            spawned(7, 2),
        ])
        .expect("folds");
        let task = state.tasks.get("a").expect("a");
        assert!(!task.latest_attempt().expect("attempt").reopened);
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn a_reopen_closes_the_held_land_cards_of_its_task_only() {
        let held = |seq, body: String| {
            ev(
                seq,
                EventKind::Escalated {
                    task: Some("a".to_string()),
                    body,
                    default_action: String::new(),
                },
            )
        };
        let state = fold_extra(vec![
            spawned(3, 1),
            ev(
                4,
                EventKind::Reported {
                    task: "a".to_string(),
                    attempt: 1,
                    status: ReportStatus::Completed,
                    summary: "done".to_string(),
                    tests: Vec::new(),
                    checks: vec![CheckReport {
                        gate: "tests".to_string(),
                        command: "cargo test".to_string(),
                        exit_code: Some(0),
                        output_tail: String::new(),
                        pre_existing: None,
                    }],
                    changed_paths: Vec::new(),
                    commit: None,
                    skills_used: Vec::new(),
                    proofs: Vec::new(),
                },
            ),
            ev(
                5,
                EventKind::ReviewSkipped {
                    task: "a".to_string(),
                    attempt: 1,
                    settings: String::new(),
                },
            ),
            held(6, crate::tick::needs_you_body_moved("a")),
            held(7, crate::tick::needs_you_body_unpinned("a")),
            held(8, crate::tick::needs_you_body_unreadable("a")),
            escalate(9),
            ev(
                10,
                EventKind::TaskReopened {
                    task: "a".to_string(),
                    attempt: 1,
                },
            ),
        ])
        .expect("folds");
        for seq in [6, 7, 8] {
            assert_eq!(
                state.closed_needs.get(&seq).map(String::as_str),
                Some(CLOSED_REOPENED),
                "seq {seq}"
            );
        }
        assert!(
            !state.closed_needs.contains_key(&9),
            "an unrelated card stays"
        );
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn a_drop_closes_the_tasks_open_asks_and_escalations() {
        let state = fold_extra(vec![
            raise(3, "review-stuck-1-1"),
            escalate(4),
            ev(
                5,
                EventKind::TaskDropped {
                    task: "a".to_string(),
                    reason: "no longer wanted".to_string(),
                },
            ),
        ])
        .expect("folds");
        assert_eq!(
            answer_of(&state, "review-stuck-1-1").as_deref(),
            Some("task dropped")
        );
        assert_eq!(
            state.closed_needs.get(&4).map(String::as_str),
            Some("task dropped")
        );
    }

    /// The installed log's sequence: a task is dropped (its review-out ask is
    /// closed by the fold), then an `ask_answered` for that ask is written. The
    /// replay takes it as a no-op and keeps the closing answer.
    #[test]
    #[allow(clippy::expect_used)]
    fn an_answer_after_a_drop_closed_the_ask_folds_as_a_no_op() {
        let state = fold_extra(vec![
            raise(3, "review-out-2"),
            ev(
                4,
                EventKind::TaskDropped {
                    task: "a".to_string(),
                    reason: "no longer wanted".to_string(),
                },
            ),
            ev(
                5,
                EventKind::AskAnswered {
                    task: "a".to_string(),
                    ask: "review-out-2".to_string(),
                    answer: "late".to_string(),
                },
            ),
        ])
        .expect("a later answer for a closed ask folds");
        assert_eq!(
            answer_of(&state, "review-out-2").as_deref(),
            Some("task dropped")
        );
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn an_override_closes_the_out_of_rounds_ask_but_not_a_question() {
        let state = fold_extra(vec![
            raise(3, "review-out-1"),
            raise(4, "q-1"),
            ev(
                5,
                EventKind::Override {
                    task: "a".to_string(),
                    rule: crate::rules::INTEGRATE_AFTER_FAILED_GATE.to_string(),
                    reason: "fine".to_string(),
                    attempt: None,
                    gate: None,
                },
            ),
        ])
        .expect("folds");
        assert_eq!(
            answer_of(&state, "review-out-1").as_deref(),
            Some("overridden")
        );
        assert_eq!(answer_of(&state, "q-1"), None);
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn a_retry_closes_the_out_of_rounds_ask() {
        let state = fold_extra(vec![
            raise(3, "review-out-1"),
            ev(
                4,
                EventKind::Spawned {
                    task: "a".to_string(),
                    attempt: 1,
                    agent: "claude".to_string(),
                    model: None,
                    worktree: "/tmp/wt".to_string(),
                    branch: "feature/a".to_string(),
                },
            ),
        ])
        .expect("folds");
        assert_eq!(
            answer_of(&state, "review-out-1").as_deref(),
            Some("retried")
        );
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn a_retry_closes_a_stuck_checks_card_but_not_a_question() {
        // MC4: a card about a pull request head outlives the attempt that made it.
        let state = fold_extra(vec![
            raise(3, "checks-stuck-2eae12c3-1"),
            raise(4, "q-1"),
            ev(
                5,
                EventKind::Spawned {
                    task: "a".to_string(),
                    attempt: 1,
                    agent: "claude".to_string(),
                    model: None,
                    worktree: "/tmp/wt".to_string(),
                    branch: "feature/a".to_string(),
                },
            ),
        ])
        .expect("folds");
        assert_eq!(
            answer_of(&state, "checks-stuck-2eae12c3-1").as_deref(),
            Some(CLOSED_CHECKS_GONE)
        );
        assert_eq!(answer_of(&state, "q-1"), None);
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn a_send_back_closes_a_stuck_checks_card() {
        // MC4: a send-back starts the next attempt with a `Spawned` event
        // (`Worker::send_back` -> `start`), and that event closes the card.
        let spawn = |seq, attempt| {
            ev(
                seq,
                EventKind::Spawned {
                    task: "a".to_string(),
                    attempt,
                    agent: "claude".to_string(),
                    model: None,
                    worktree: "/tmp/wt".to_string(),
                    branch: "feature/a".to_string(),
                },
            )
        };
        let state = fold_extra(vec![
            spawn(3, 1),
            ev(
                4,
                EventKind::Reported {
                    task: "a".to_string(),
                    attempt: 1,
                    status: ReportStatus::Failed,
                    summary: "could not".to_string(),
                    tests: Vec::new(),
                    checks: Vec::new(),
                    changed_paths: Vec::new(),
                    commit: None,
                    skills_used: Vec::new(),
                    proofs: Vec::new(),
                },
            ),
            raise(5, "checks-stuck-2eae12c3-1"),
            ev(
                6,
                EventKind::Spawned {
                    task: "a".to_string(),
                    attempt: 2,
                    agent: "claude".to_string(),
                    model: None,
                    worktree: "/tmp/wt".to_string(),
                    branch: "feature/a".to_string(),
                },
            ),
        ])
        .expect("folds");
        assert_eq!(
            answer_of(&state, "checks-stuck-2eae12c3-1").as_deref(),
            Some(CLOSED_CHECKS_GONE)
        );
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn a_closed_pull_request_and_a_new_review_close_a_stuck_checks_card() {
        let state = fold_extra(vec![
            raise(3, "checks-stuck-2eae12c3-1"),
            ev(
                4,
                EventKind::TaskPrClosed {
                    task: "a".to_string(),
                    number: 9,
                },
            ),
        ])
        .expect("folds");
        assert_eq!(
            answer_of(&state, "checks-stuck-2eae12c3-1").as_deref(),
            Some(CLOSED_CHECKS_GONE)
        );
    }

    #[test]
    fn a_task_landed_with_nothing_to_merge_is_done() {
        let state = match fold_extra(vec![ev(
            3,
            EventKind::TaskLanded {
                task: "a".to_string(),
                base: "main".to_string(),
                head: "bbb222".to_string(),
                number: None,
                outcome: LandOutcome::NothingToMerge,
            },
        )]) {
            Ok(state) => state,
            Err(err) => panic!("a nothing-to-merge landing must fold: {err}"),
        };
        let task = match state.tasks.get("a") {
            Some(task) => task,
            None => panic!("task a must exist"),
        };
        assert_eq!(
            task.status,
            TaskStatus::Integrated,
            "a landing that found nothing to merge still settles the task"
        );
        assert!(task.pr.is_none());
        assert_eq!(
            task.nothing_to_merge.as_deref(),
            Some("bbb222"),
            "the landing's head is kept, so a board can say nothing to merge"
        );
    }

    #[test]
    fn a_task_approval_without_its_pull_request_is_refused() {
        let state = match fold_extra(vec![]) {
            Ok(state) => state,
            Err(err) => panic!("the bare run must fold: {err}"),
        };
        let kind = EventKind::TaskApproved {
            task: "a".to_string(),
            number: 12,
            head_sha: "bbb222".to_string(),
        };
        assert!(matches!(
            state.check(&kind, 3_000),
            Err(RuleError::UnopenedPullRequest { number: 12 })
        ));
    }

    #[test]
    fn an_agent_cannot_approve_a_task_pull_request() {
        let mut events = log("a", "no_main_push");
        events.truncate(2);
        events.push(ev(
            3,
            EventKind::TaskPrOpened {
                task: "a".to_string(),
                number: 12,
                url: "https://example.invalid/pull/12".to_string(),
                head: "shprd/r1/a".to_string(),
            },
        ));
        events.push(Event {
            seq: 4,
            at_ms: 4_000,
            actor: Actor::Orchestrator,
            kind: EventKind::TaskApproved {
                task: "a".to_string(),
                number: 12,
                head_sha: "bbb222".to_string(),
            },
        });
        assert!(matches!(
            RunState::fold(&events),
            Err(RuleError::NotHuman {
                actor: Actor::Orchestrator
            })
        ));
    }

    #[test]
    fn a_task_pull_request_for_a_dropped_task_is_refused() {
        let state = match fold_extra(vec![ev(
            3,
            EventKind::TaskDropped {
                task: "a".to_string(),
                reason: "not doing it".to_string(),
            },
        )]) {
            Ok(state) => state,
            Err(err) => panic!("a drop must fold: {err}"),
        };
        let kind = EventKind::TaskPrOpened {
            task: "a".to_string(),
            number: 12,
            url: "https://example.invalid/pull/12".to_string(),
            head: "shprd/r1/a".to_string(),
        };
        assert!(matches!(
            state.check(&kind, 4_000),
            Err(RuleError::TaskIsDropped { .. })
        ));
    }

    #[test]
    fn a_merge_without_an_opened_pull_request_is_refused() {
        let state = match fold_extra(vec![]) {
            Ok(state) => state,
            Err(err) => panic!("the bare run must fold: {err}"),
        };
        let kind = EventKind::PrMerged {
            number: 7,
            head: "abc1234".to_string(),
        };
        assert!(matches!(
            state.check(&kind, 3_000),
            Err(RuleError::UnknownPullRequest { number: 7 })
        ));
    }

    #[test]
    fn a_merge_of_another_pull_request_is_refused() {
        let state = match fold_extra(vec![ev(
            3,
            EventKind::PrOpened {
                number: 7,
                url: "https://example.invalid/pr/7".to_string(),
                head: "shprd/r1/int".to_string(),
            },
        )]) {
            Ok(state) => state,
            Err(err) => panic!("opening a pull request must fold: {err}"),
        };
        let kind = EventKind::PrMerged {
            number: 8,
            head: "abc1234".to_string(),
        };
        assert!(matches!(
            state.check(&kind, 4_000),
            Err(RuleError::UnknownPullRequest { number: 8 })
        ));
    }

    #[test]
    fn a_task_status_folds_into_the_task_it_names() {
        let state = match fold_extra(vec![
            ev(
                3,
                EventKind::TaskStatus {
                    task: "a".to_string(),
                    message: "halfway through".to_string(),
                    progress: Some(50),
                },
            ),
            ev(
                4,
                EventKind::TaskStatus {
                    task: "a".to_string(),
                    message: "nearly there".to_string(),
                    progress: None,
                },
            ),
        ]) {
            Ok(state) => state,
            Err(err) => panic!("status lines must fold: {err}"),
        };
        let task = match state.tasks.get("a") {
            Some(task) => task,
            None => panic!("task a must exist"),
        };
        let status = match &task.last_status {
            Some(status) => status,
            None => panic!("the status line must be kept: {task:?}"),
        };
        assert_eq!(status.message, "nearly there", "the newest one wins");
        assert_eq!(status.progress, None);
        assert_eq!(status.seq, 4);
        assert_eq!(
            task.status,
            TaskStatus::Queued,
            "a progress line must not move the task's status"
        );
    }

    #[test]
    fn a_resource_event_must_name_a_known_task() {
        let state = match fold_extra(vec![]) {
            Ok(state) => state,
            Err(err) => panic!("the bare run must fold: {err}"),
        };
        let kind = EventKind::Resource {
            action: ResourceAction::Created,
            kind: ResourceKind::Branch,
            name: "shprd/r1/a".to_string(),
            task: Some("ghost".to_string()),
        };
        assert!(matches!(
            state.check(&kind, 3_000),
            Err(RuleError::UnknownTask { .. })
        ));
    }
}

#[cfg(test)]
mod review_base_tests {
    use super::RunInfo;

    #[test]
    fn the_review_base_is_the_landings_target() {
        let run = RunInfo {
            run_id: String::from("r1"),
            repo: String::from("/repo"),
            base_branch: String::from("main"),
            integration_branch: String::from("integration/m8"),
        };
        assert_eq!(run.review_base(true), "integration/m8");
        // A pull request lands on the run's base branch.
        assert_eq!(run.review_base(false), "main");
    }
}
