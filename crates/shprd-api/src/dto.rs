//! The data-transfer objects the API answers with, and the TypeScript they
//! generate.
//!
//! Everything a client reads or writes goes through one of these types. They
//! are plain JSON both ways, derived from the fold by `shprd-server`, and
//! every one of them is exported to `web/src/gen/` as a TypeScript type (see
//! [`exports`]) so the web app and a Herdr mod never hand-write the
//! shapes.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use shprd_core::ask::AskKind;
use shprd_core::state::TaskStatus;
#[cfg(feature = "export-ts")]
use ts_rs::TS;

/// Where a task sits in the run, as the web reads it.
///
/// It is the fold's [`TaskStatus`] with `Serialize` and a TypeScript type on
/// it; nothing derives it here, so the board and the CLI never disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "TaskStatusDto.ts"))]
pub enum TaskStatusDto {
    /// Added to the plan, no agent has run it.
    Queued,
    /// An agent is working on it.
    Working,
    /// The agent reported a completed outcome for the current attempt.
    Reported,
    /// Its gates passed.
    Passed,
    /// It failed, or an attempt reported blocked or failed.
    Failed,
    /// Its work landed on the integration branch.
    Integrated,
    /// A human decided the task will not be done.
    Dropped,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

impl From<TaskStatus> for TaskStatusDto {
    fn from(status: TaskStatus) -> Self {
        match status {
            TaskStatus::Queued => Self::Queued,
            TaskStatus::Working => Self::Working,
            TaskStatus::Reported => Self::Reported,
            TaskStatus::Passed => Self::Passed,
            TaskStatus::Failed => Self::Failed,
            TaskStatus::Integrated => Self::Integrated,
            TaskStatus::Dropped => Self::Dropped,
        }
    }
}

/// What a task is for: the fold's [`shprd_core::event::TaskMode`] with a
/// TypeScript type on it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "TaskModeDto.ts"))]
pub enum TaskModeDto {
    /// A change to the code: checks, review and landing apply.
    #[default]
    Code,
    /// An investigation that reports findings and changes nothing.
    Research,
    /// A conversation with the person that changes nothing.
    Chat,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

impl From<shprd_core::event::TaskMode> for TaskModeDto {
    fn from(mode: shprd_core::event::TaskMode) -> Self {
        match mode {
            shprd_core::event::TaskMode::Code => Self::Code,
            shprd_core::event::TaskMode::Research => Self::Research,
            shprd_core::event::TaskMode::Chat => Self::Chat,
        }
    }
}

impl From<TaskModeDto> for shprd_core::event::TaskMode {
    fn from(mode: TaskModeDto) -> Self {
        match mode {
            TaskModeDto::Research => Self::Research,
            TaskModeDto::Chat => Self::Chat,
            TaskModeDto::Code | TaskModeDto::Unknown => Self::Code,
        }
    }
}

/// The eight words a board row can show, from M8.5's status rules.
///
/// It is [`shprd_views::derived::DerivedStatus`] with a TypeScript type on it:
/// the service derives it from the fold and hands it to the client beside the
/// stored [`TaskStatusDto`], so a card and the CLI's `status` never disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "DerivedStatusDto.ts"))]
pub enum DerivedStatusDto {
    /// Added, nothing started on it.
    ToDo,
    /// Starts by itself at a time.
    Scheduled,
    /// Waits for something before it may start.
    Queued,
    /// An agent is on it, or the engine is finishing its work.
    Working,
    /// Nothing moves without the person.
    NeedsYou,
    /// Its agent is at rest and said ready; what is left is the person's.
    Ready,
    /// Its merge is under way, and nothing about it is the person's.
    Merging,
    /// Finished, or it never will be.
    Done,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

impl From<shprd_views::derived::DerivedStatus> for DerivedStatusDto {
    fn from(status: shprd_views::derived::DerivedStatus) -> Self {
        use shprd_views::derived::DerivedStatus;
        match status {
            DerivedStatus::ToDo => Self::ToDo,
            DerivedStatus::Scheduled => Self::Scheduled,
            DerivedStatus::Queued => Self::Queued,
            DerivedStatus::Working => Self::Working,
            DerivedStatus::NeedsYou => Self::NeedsYou,
            DerivedStatus::Ready => Self::Ready,
            DerivedStatus::Merging => Self::Merging,
            DerivedStatus::Done => Self::Done,
        }
    }
}

/// Why a task reads Needs you.
///
/// It is [`shprd_views::derived::Need`] with a TypeScript type on it: an ask,
/// something shprd found, an agent that went quiet, no agent left, or a
/// provider cut whose retries are used up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "NeedKindDto.ts"))]
pub enum NeedKindDto {
    /// Something shprd found that only the person can settle.
    Attention,
    /// The agent asks something: a question, a permission, a plan, a folder to
    /// trust.
    Asks,
    /// The agent went quiet without saying ready.
    Reply,
    /// No agent is left on it.
    Stopped,
    /// Its provider cut it off and the retries are used up.
    Provider,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

impl From<shprd_views::derived::Need> for NeedKindDto {
    fn from(need: shprd_views::derived::Need) -> Self {
        use shprd_views::derived::Need;
        match need {
            Need::Attention => Self::Attention,
            Need::Asks => Self::Asks,
            Need::Reply => Self::Reply,
            Need::Stopped => Self::Stopped,
            Need::Provider => Self::Provider,
        }
    }
}

/// What an agent reported about an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "ReportStatusDto.ts"))]
pub enum ReportStatusDto {
    /// The attempt finished its scope and is ready to integrate.
    Completed,
    /// The attempt stopped on something it could not resolve.
    Blocked,
    /// The attempt failed.
    Failed,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

impl From<shprd_core::event::ReportStatus> for ReportStatusDto {
    fn from(status: shprd_core::event::ReportStatus) -> Self {
        match status {
            shprd_core::event::ReportStatus::Completed => Self::Completed,
            shprd_core::event::ReportStatus::Blocked => Self::Blocked,
            shprd_core::event::ReportStatus::Failed => Self::Failed,
        }
    }
}

/// How bad a gate finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "SeverityDto.ts"))]
pub enum SeverityDto {
    /// Must be fixed before integration.
    Critical,
    /// Should be fixed before integration.
    Major,
    /// Worth fixing, not blocking.
    Minor,
    /// Cosmetic.
    Trivial,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

impl From<shprd_core::event::Severity> for SeverityDto {
    fn from(severity: shprd_core::event::Severity) -> Self {
        match severity {
            shprd_core::event::Severity::Critical => Self::Critical,
            shprd_core::event::Severity::Major => Self::Major,
            shprd_core::event::Severity::Minor => Self::Minor,
            shprd_core::event::Severity::Trivial => Self::Trivial,
        }
    }
}

/// The run's identity, as the header of a board shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "RunDto.ts"))]
pub struct RunDto {
    /// Run identifier.
    pub id: String,
    /// Repository the run works on.
    pub repo: String,
    /// Branch the run was cut from.
    pub base_branch: String,
    /// Branch landed work is integrated on.
    pub integration_branch: String,
}

/// One step of the last advance pass that failed.
///
/// It is the smallest thing that lets a board say what went wrong instead of
/// showing an empty board: which task, which step, and the error the step was
/// given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "FailedStepDto.ts"))]
pub struct FailedStepDto {
    /// The task the step was about; empty when it was the pass's own failure.
    pub task: String,
    /// What the step was, e.g. `start`, `review`, `land`, or `pass`.
    pub step: String,
    /// Why it failed, one line.
    pub error: String,
}

/// What the last advance pass did, as a board reads it.
///
/// A pass that fails a step goes on with the others and leaves the run where it
/// was for that task, so the failure would otherwise be invisible: it is in the
/// service's own output at best, and `/api/state` shows the tasks as they were.
/// This is that pass, mirrored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "LastTickDto.ts"))]
pub struct LastTickDto {
    /// When the pass finished, ms since the Unix epoch.
    pub at_ms: u64,
    /// How many steps it ran, the failed ones included.
    pub steps: usize,
    /// Every step that failed, in plan order.
    pub failed: Vec<FailedStepDto>,
}

/// One task of the run plan, with its progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "TaskDto.ts"))]
pub struct TaskDto {
    /// Task id.
    pub id: String,
    /// Human-readable title.
    pub title: String,
    /// Where the task is in its lifecycle, as the log stores it.
    pub status: TaskStatusDto,
    /// What the task is for. A research or chat task changes no code: it runs no
    /// checks, is not reviewed and lands nothing, and the board labels it.
    #[serde(default)]
    pub mode: TaskModeDto,
    /// A research worker's findings, for the person to read; absent for any
    /// other task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub findings: Option<String>,
    /// The word a person sees for it, from M8.5's status rules, with why it
    /// needs them when it does.
    pub derived: TaskDerivedDto,
    /// Repo-relative paths the task may change.
    pub scope: Vec<String>,
    /// What must be true when the task is done.
    pub acceptance: Vec<String>,
    /// Free-form tags.
    pub tags: Vec<String>,
    /// Skills the agent is told to load.
    pub skills: Vec<String>,
    /// Tasks that must be integrated first.
    pub deps: Vec<String>,
    /// Why a human dropped it, once one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub dropped_reason: Option<String>,
    /// The last progress line an agent recorded, with how far it said it had
    /// got.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub last_status: Option<TaskProgressDto>,
    /// The newest question this task's worker put to the coordinator: still
    /// waiting on it, or with the coordinator's own answer. Absent when the
    /// worker asked none, or the coordinator passed the last one on to the
    /// person (that one is a card).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub coordinator_ask: Option<CoordinatorAskDto>,
    /// Attempts made so far, in order.
    pub attempts: Vec<AttemptDto>,
    /// The task's own pull request, once a landing opened one.
    ///
    /// `null` is the normal answer for a repository with no forge: a local
    /// landing merges the branch into its base and opens nothing, so a card
    /// that drew a pull request row for it would be inventing one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub pr: Option<TaskPrDto>,
    /// The id of the space this task belongs to (`spaces[].id`): the one
    /// repository this service serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub space: Option<String>,
    /// A short group word for the Graph view, from a `phase:<word>` tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub phase: Option<String>,
    /// True exactly when a person accepted the task's newest failure with an
    /// `integrate_after_failed_gate` override: it then reads Ready and Accept is
    /// offered although its status is still failed.
    #[serde(default)]
    pub accepted_failure: bool,
    /// Why landing would refuse this task right now (`rules::ready_to_land`):
    /// no passing review, a failing hand-in check, a failed gate. Absent when
    /// the task would land, or has already landed or been dropped. The Accept
    /// button is offered disabled with this reason rather than recording an
    /// approval that landing then refuses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub accept_blocked: Option<String>,
    /// True when `accept_blocked` is a same-vendor review
    /// (`RuleError::ReviewNotIndependent`): a person's override releases the
    /// task, so a board offers the Override button for it.
    #[serde(default)]
    pub override_releases: bool,
    /// True when the task's review failed with no round left and its card is
    /// still open: the row then offers `Accept anyway` (one press records the
    /// override and lands the task), beside Reopen and Drop.
    #[serde(default)]
    pub accept_anyway: bool,
    /// The findings of that failed review still standing, one line each. Empty
    /// unless `accept_anyway`.
    #[serde(default)]
    pub spent_findings: Vec<String>,
    /// True when the engine's land step waits for this task's Accept (the merge
    /// policy asks, or its diff touches a protected path it did not declare):
    /// exactly the tasks a board shows under For you, each with a working
    /// Accept button.
    #[serde(default)]
    pub awaits_accept: bool,
    /// This task's place in the landing queue (1 is landing now), when a person
    /// accepted it and it has not landed. The queue lands one task at a time,
    /// in the order the tasks were accepted.
    #[serde(default)]
    pub landing_place: Option<u32>,
    /// How many accepted tasks are in the landing queue, when this one is.
    #[serde(default)]
    pub landing_total: Option<u32>,
    /// The word of the task's review button, decided once by the service so no
    /// board derives it: `accept` when the task waits on the person, else
    /// `review`. A payload without it comes from an old service: read it as
    /// `review`.
    #[serde(default)]
    pub row_action: RowActionDto,
    /// When the task was added, ms since the Unix epoch.
    ///
    /// A board shows the newest work first and folds a run's old leftovers out
    /// of the way by it.
    pub added_at_ms: u64,
    /// When something last happened to the task (any event naming it but a
    /// progress line), ms since the Unix epoch. An open task untouched for hours
    /// is stale: a board offers to clear such tasks together.
    pub touched_at_ms: u64,
}

/// Whether a task's pull request has been merged.
///
/// It is the fold's [`shprd_core::state::PrInfo::merged`] as a word: a board row
/// has room for two states and a person decides by them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "PrStateDto.ts"))]
pub enum PrStateDto {
    /// The forge has not merged it, and landing still waits on it.
    Open,
    /// It was merged: the task's work is in its base branch.
    Merged,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

/// A task's own pull request, as its card reads it.
///
/// The per-task workflow gives every task its own pull request into the run's
/// base branch, so this is where a person goes to read, approve or merge the
/// work. A task that landed locally has none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "TaskPrDto.ts"))]
pub struct TaskPrDto {
    /// The forge's number for it, as a person writes it (`#12`).
    pub number: u64,
    /// The URL to open: the forge's page for it.
    pub url: String,
    /// The branch it proposes to merge.
    pub head: String,
    /// Whether it is open or merged.
    pub state: PrStateDto,
    /// Whether a human approved it in shprd, at the head the log recorded.
    pub approved: bool,
}

/// One task as a person sees it: its derived word, and why it needs them.
///
/// The service derives it from the fold (M8.5's [`shprd_views::derived`]
/// rules), an open ask included, so a card shows **Needs you** while an agent
/// waits. It reads the log alone: a task whose agent went quiet without saying
/// ready reads as Working here rather than claiming an agent stopped, since the
/// snapshot handler has no terminal to look at (the service's own tick does).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "TaskDerivedDto.ts"))]
pub struct TaskDerivedDto {
    /// The eight-word status a row shows.
    pub status: DerivedStatusDto,
    /// Why it needs the person, when it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub need: Option<NeedKindDto>,
    /// The row's second line, at most 40 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub reason: Option<String>,
    /// Whether the row is the person's. A row the coordinator settles itself
    /// (an operational card, a stopped agent) still reads Needs you, so the
    /// person can see it, but is not counted in For you or the Needs you
    /// badge. A payload without it comes from an old service: read it as true.
    #[serde(default = "yes")]
    pub for_you: bool,
}

/// The word on a task's review button (`TaskDto::row_action`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "RowActionDto.ts"))]
pub enum RowActionDto {
    /// The task waits on the person: the button reads Accept.
    Accept,
    /// Anything else with a button: it reads Review.
    #[default]
    Review,
    /// A Ready task whose Accept is refused and whose way forward is a send-back.
    Reopen,
    /// A Ready task whose Accept is refused only by a review the person may release.
    Override,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

/// `true`, for a field that an older service never sent.
fn yes() -> bool {
    true
}

/// The last progress line an agent recorded for a task.
///
/// It is what a board row shows under the task's name — "halfway, 50%" — and it
/// never moves the task's derived status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "TaskProgressDto.ts"))]
pub struct TaskProgressDto {
    /// The short line the agent reported, trimmed and capped.
    pub message: String,
    /// How far along it said the task was, from 0 to 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub progress: Option<u8>,
    /// The log sequence that recorded it.
    pub seq: u64,
}

/// A worker's question to the coordinator, and what the coordinator said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "CoordinatorAskDto.ts"))]
pub struct CoordinatorAskDto {
    /// The ask's id, unique inside the task.
    pub id: String,
    /// What the worker asked.
    pub question: String,
    /// The coordinator's answer; absent while it has not answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub answer: Option<String>,
}

/// One attempt at a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "AttemptDto.ts"))]
pub struct AttemptDto {
    /// Attempt number, starting at 1.
    pub n: u32,
    /// The agent that ran it.
    pub agent: String,
    /// Model the agent ran on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub model: Option<String>,
    /// Worktree the agent worked in.
    pub worktree: String,
    /// Branch the agent committed on.
    pub branch: String,
    /// The agent's report, once it has reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub report: Option<ReportDto>,
    /// Gates run against this attempt, in order.
    pub gates: Vec<GateDto>,
    /// Reviews dispatched for this attempt, in order.
    pub reviews: Vec<ReviewDto>,
}

/// What an agent reported about an attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ReportDto.ts"))]
pub struct ReportDto {
    /// Outcome of the attempt.
    pub status: ReportStatusDto,
    /// What the agent says it did.
    pub summary: String,
    /// Test commands the agent ran, with their result.
    pub tests: Vec<String>,
    /// The gates the agent ran for the hand-in, with their result.
    ///
    /// This is what the accept card's Checks section reads: the commands the
    /// worker really ran and what each said, which is the half of a hand-in a
    /// person can check for themselves. Empty for a report recorded before
    /// hand-ins carried checks.
    pub checks: Vec<CheckDto>,
    /// Normalized paths the agent changed.
    pub changed_paths: Vec<String>,
    /// Commit the agent made, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub commit: Option<String>,
    /// Skills the agent used.
    pub skills_used: Vec<String>,
    /// Where the attempt left its proof, as the worker named it (paths inside
    /// its worktree). The accept card lists them.
    #[serde(default)]
    pub proofs: Vec<String>,
}

/// One gate the agent ran for its hand-in.
///
/// It is the worker's own record of a check — the gate's name, the command, its
/// exit code and the tail of what it printed — so a person reading the accept
/// card sees what ran rather than a claim that it passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "CheckDto.ts"))]
pub struct CheckDto {
    /// The gate's name, e.g. `tests` or `lint`.
    pub gate: String,
    /// The command, as the worker ran it.
    pub command: String,
    /// Its exit code, or `null` when a timeout killed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub exit_code: Option<i32>,
    /// The last lines it printed, capped.
    pub output_tail: String,
}

/// The outcome of one gate against one attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "GateDto.ts"))]
pub struct GateDto {
    /// Gate name.
    pub gate: String,
    /// Whether it passed.
    pub passed: bool,
    /// What it found.
    pub findings: Vec<FindingDto>,
    /// True when the gate carried a reviewer's provenance.
    ///
    /// A review gate without it was recorded by something other than the
    /// reviewer's packet, which is not an independent review.
    pub proven: bool,
}

/// One finding a gate reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "FindingDto.ts"))]
pub struct FindingDto {
    /// How bad it is.
    pub severity: SeverityDto,
    /// One-line title.
    pub title: String,
    /// Where it is, e.g. `crates/shprd-core/src/log.rs:42`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub location: Option<String>,
    /// The full detail, including what to do about it.
    pub detail: String,
}

/// What the person may say about one finding or decision of a review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "RemarkAnswerDto.ts"))]
pub enum RemarkAnswerDto {
    /// Seen, and it is what the person wants.
    AcceptedAsIs,
    /// The agent should change it.
    FixIt,
    /// Not for this task: a new task takes it.
    FollowUp,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

impl From<shprd_core::review::RemarkAnswer> for RemarkAnswerDto {
    fn from(answer: shprd_core::review::RemarkAnswer) -> Self {
        use shprd_core::review::RemarkAnswer as A;
        match answer {
            A::AcceptedAsIs => Self::AcceptedAsIs,
            A::FixIt => Self::FixIt,
            A::FollowUp => Self::FollowUp,
        }
    }
}

/// An answer this build does not know (a newer client's) cannot be recorded.
impl TryFrom<RemarkAnswerDto> for shprd_core::review::RemarkAnswer {
    type Error = String;

    fn try_from(answer: RemarkAnswerDto) -> Result<Self, String> {
        match answer {
            RemarkAnswerDto::AcceptedAsIs => Ok(Self::AcceptedAsIs),
            RemarkAnswerDto::FixIt => Ok(Self::FixIt),
            RemarkAnswerDto::FollowUp => Ok(Self::FollowUp),
            RemarkAnswerDto::Unknown => Err("that answer is not one this service knows".into()),
        }
    }
}

/// A choice the worker disclosed, listed for the person to confirm on the
/// "ready to land" card, apart from the review's findings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "DecisionDto.ts"))]
pub struct DecisionDto {
    /// Its place in the review, counted from 1; what an answer names.
    pub index: u32,
    /// What the worker chose.
    pub title: String,
    /// Why it matters.
    pub detail: String,
    /// The person's answer, once there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub answer: Option<RemarkAnswerDto>,
}

impl From<shprd_core::review::DecisionToConfirm> for DecisionDto {
    fn from(decision: shprd_core::review::DecisionToConfirm) -> Self {
        Self {
            index: decision.index,
            title: decision.title,
            detail: decision.detail,
            answer: decision.answer.map(RemarkAnswerDto::from),
        }
    }
}

/// The decisions of one attempt's review, for the "ready to land" card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "DecisionsDto.ts"))]
pub struct DecisionsDto {
    /// The attempt whose review it is.
    pub attempt: u32,
    /// What the worker chose and said so, with the person's answers.
    pub decisions: Vec<DecisionDto>,
}

/// Answer one finding or decision of a task's review.
///
/// The service records it as an event; the first answer to a remark stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "AnswerRemarkRequest.ts"))]
pub struct AnswerRemarkRequest {
    /// The attempt whose review it is.
    pub attempt: u32,
    /// Whether it is a finding or a decision.
    pub of: RemarkOfDto,
    /// Which one, counted from 1.
    pub index: u32,
    /// What the person says about it.
    pub answer: RemarkAnswerDto,
}

/// What kind of remark an answer is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "RemarkOfDto.ts"))]
pub enum RemarkOfDto {
    /// A defect the reviewer found.
    Finding,
    /// A choice the worker disclosed.
    Decision,
}

impl AnswerRemarkRequest {
    /// The remark this request names.
    pub fn remark(&self) -> shprd_core::review::RemarkRef {
        match self.of {
            RemarkOfDto::Finding => shprd_core::review::RemarkRef::Finding(self.index),
            RemarkOfDto::Decision => shprd_core::review::RemarkRef::Decision(self.index),
        }
    }
}

/// A review handed to a reviewer for an attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ReviewDto.ts"))]
pub struct ReviewDto {
    /// The agent string the review was handed to.
    pub reviewer: String,
    /// True when the reviewer shares the author's vendor.
    pub degraded: bool,
    /// True when the reviewer's model cannot read images, so no reviewer saw
    /// the screenshots the worker named; the person can open them on the board.
    #[serde(default)]
    pub screenshots_unseen: bool,
}

/// What the run knows about one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "AgentDto.ts"))]
pub struct AgentDto {
    /// The agent's id.
    pub id: String,
    /// Whether the agent is on cooldown.
    pub dry: bool,
    /// Why it is dry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub dry_reason: Option<String>,
    /// When it is expected back, ms since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub dry_until_ms: Option<u64>,
}

/// What an agent is waiting for, as a card shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "AskKindDto.ts"))]
pub enum AskKindDto {
    /// The agent asks a question and waits for an answer.
    Question,
    /// The agent asks permission to run a tool.
    Permission,
    /// The agent offers a plan and waits for approval.
    Plan,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

impl From<AskKind> for AskKindDto {
    fn from(kind: AskKind) -> Self {
        match kind {
            AskKind::Question => Self::Question,
            AskKind::Permission => Self::Permission,
            AskKind::Plan => Self::Plan,
        }
    }
}

/// One ask still waiting for the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "AskDto.ts"))]
pub struct AskDto {
    /// Its id, unique inside the task.
    pub id: String,
    /// The task it belongs to.
    pub task: String,
    /// Question, permission or plan.
    pub kind: AskKindDto,
    /// What the person is asked.
    pub text: String,
    /// The choices a card offers, when it has any.
    pub options: Vec<String>,
    /// When it was raised, ms since the Unix epoch.
    pub created_at_ms: u64,
    /// When it stops being open, ms since the Unix epoch, when it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub expires_at_ms: Option<u64>,
}

/// What `GET /api/asks` answers with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "AskListDto.ts"))]
pub struct AskListDto {
    /// Every open ask, oldest first.
    pub asks: Vec<AskDto>,
}

/// The body of `POST /api/asks/answer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "AnswerAsk.ts"))]
pub struct AnswerAsk {
    /// The task the ask belongs to.
    pub task: String,
    /// The ask to answer.
    pub ask: String,
    /// What the person answered: `allow`/`deny`, `approve`/`reject`, or their
    /// own words for a question.
    pub answer: String,
}

/// What answering an ask answers with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "AskReply.ts"))]
pub struct AskReply {
    /// True; a refusal answers with [`ErrorBody`] and a failure status.
    pub ok: bool,
    /// The ask as it now stands, with its answer.
    pub ask: AskDto,
}

/// Something waiting on a human.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "NeedDto.ts"))]
pub struct NeedDto {
    /// The task it concerns, when it is not run-wide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub task: Option<String>,
    /// What needs deciding.
    pub body: String,
    /// The action taken if nobody answers.
    pub default_action: String,
    /// The log sequence that raised it.
    pub seq: u64,
    /// Whether the person chooses (`decision`) or is only told (`notice`).
    ///
    /// A payload without one comes from an old service: read it as a decision.
    #[serde(default)]
    pub kind: CardKindDto,
    /// The ids of the buttons the card offers, first is the primary: `review`,
    /// `retry`, `retry_review`, `resend_brief`, `drop`, `ask_assistant`,
    /// `reply`, `dismiss`. Never empty for a card the service classified.
    #[serde(default)]
    pub actions: Vec<String>,
    /// Cards with one key are one question: a client draws one card per key.
    #[serde(default)]
    pub key: String,
    /// Whether the person is asked (`true`), or the coordinator settles it and
    /// is told as news (`false`: an operational card about the run itself).
    ///
    /// A payload without one comes from an old service: read it as the person's.
    #[serde(default = "yes")]
    pub for_you: bool,
}

/// What a row of the person's needs list is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "NeedsYouKindDto.ts"))]
pub enum NeedsYouKindDto {
    /// A task that needs the person.
    #[default]
    Task,
    /// A task that is ready for the person's review.
    Ready,
    /// The run's integration pull request.
    IntegrationPr,
    /// A run-wide card: it names no task.
    RunWide,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

/// One row of the person's needs list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "NeedsYouItemDto.ts"))]
pub struct NeedsYouItemDto {
    /// What the row is about.
    pub kind: NeedsYouKindDto,
    /// The task, for a task row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub task: Option<String>,
    /// The card's key, for a run-wide row (cards with one key are one row).
    #[serde(default)]
    pub key: String,
    /// The words the row says.
    pub text: String,
}

/// The one list of what is waiting on the person, with its count.
///
/// Every client draws `items` and shows `count`: the badge cannot say 2 beside
/// a list that is empty. `count` is the items that are not `ready` (a Ready
/// task is listed, and counted apart in the board's Ready count).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "NeedsYouDto.ts"))]
pub struct NeedsYouDto {
    /// How many items need the person (every item but `ready`).
    pub count: u32,
    /// The rows: needs-you tasks, ready tasks, the pull request, run-wide cards.
    pub items: Vec<NeedsYouItemDto>,
}

/// Whether a card asks the person to choose or only tells them something.
///
/// It is [`shprd_views::cards::CardKind`] with a TypeScript type on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "CardKindDto.ts"))]
pub enum CardKindDto {
    /// shprd stopped and the person chooses.
    #[default]
    Decision,
    /// shprd tells; nothing is left to choose, and it never makes a task Needs you.
    Notice,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

impl From<shprd_views::cards::CardKind> for CardKindDto {
    fn from(kind: shprd_views::cards::CardKind) -> Self {
        match kind {
            shprd_views::cards::CardKind::Decision => Self::Decision,
            shprd_views::cards::CardKind::Notice => Self::Notice,
        }
    }
}

/// The whole board: one snapshot, rebuilt from the fold on every request.
///
/// It is the small part of the run a UI draws — the run's identity, every task
/// with its attempts, the agents' dry marks, and what is waiting on a human. A
/// client that needs the whole log asks [`ChangeDto`] instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "SnapshotDto.ts"))]
pub struct SnapshotDto {
    /// The log sequence this snapshot was folded up to.
    pub seq: u64,
    /// The version of this board as served: the `ETag` of `GET /api/state`, which a
    /// client sends back as `?since=` (or `If-None-Match`) to get a `304` while
    /// nothing changed. It is in the body too, for a client that cannot read a
    /// response's headers (a Herdr mod's `fetch`). `None` when the board was not
    /// served through the cache (a fold read directly, a test).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub version: Option<String>,
    /// The run's identity, once it has started; `null` before `shprd run start`.
    #[serde(default)]
    pub run: Option<RunDto>,
    /// What the last advance pass did, once one has run against this
    /// repository. A pass that failed a step is what a board shows as
    /// "something went wrong", rather than an unchanged board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub last_tick: Option<LastTickDto>,
    /// The shprd version the installed desktop layout was just brought up to, when
    /// this service's start did it. The desktop tells the person once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub layout_updated: Option<String>,
    /// What the person can do about a board that cannot advance on its own —
    /// no run started, for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub hint: Option<String>,
    /// Every task, in id order.
    pub tasks: Vec<TaskDto>,
    /// Every agent the run has seen.
    pub agents: Vec<AgentDto>,
    /// Everything waiting on a human, oldest first.
    pub needs: Vec<NeedDto>,
    /// Every ask still waiting for the person, oldest first.
    pub asks: Vec<AskDto>,
    /// What is waiting on the person, as one list with its count. Absent from an
    /// old service: a client then counts for itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub needs_you: Option<NeedsYouDto>,
    /// Whether the run has finished.
    pub finished: bool,
    /// Whether the run is paused: the engine starts nothing new and lands
    /// nothing until it is resumed. Absent from an old service: not paused.
    #[serde(default)]
    pub paused: bool,
    /// How the open run can be ended from the board: Close run when its work is
    /// done, End run keeping branches when it is not. Absent from an old service
    /// and once the run has finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub run_end: Option<RunEndDto>,
    /// The integration pull request, once every task has landed or been
    /// dropped: the one card besides a protected-path accept that is the
    /// person's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub integration_pr: Option<IntegrationPrDto>,
    /// The release flow the engine read from the repository's own docs when the
    /// space was made, that differs from the settings and waits for one click:
    /// Confirm writes it for this repository, Dismiss keeps the settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub release_flow: Option<ReleaseFlowDto>,
    /// The spaces the sidebar's tree draws: one per repository this service
    /// serves.
    #[serde(default)]
    pub spaces: Vec<SpaceDto>,
    /// The agents the host has, headless: no tab and no space of their own.
    #[serde(default)]
    pub live_agents: Vec<LiveAgentDto>,
    /// What each role is called, by role id (`coordinator`, `worker`, …): the
    /// person's own name for it, or its built-in title. Every screen that shows a
    /// role shows this word.
    #[serde(default)]
    pub role_titles: std::collections::BTreeMap<String, String>,
}

/// A release flow read from a repository's docs, waiting for the person's word.
///
/// Only the parts that differ from the settings in force are set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ReleaseFlowDto.ts"))]
pub struct ReleaseFlowDto {
    /// The doc it was read from, e.g. `CONTRIBUTING.md`.
    pub source: String,
    /// The branch work lands on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub target: Option<String>,
    /// How a release branch syncs to it: `merge`, `rebase` or `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub sync: Option<String>,
    /// The checks that gate a release.
    #[serde(default)]
    pub checks: Vec<String>,
}

/// The body of `POST /api/release-flow`: the person's answer to the card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ReleaseFlowAnswerDto.ts"))]
pub struct ReleaseFlowAnswerDto {
    /// `confirm` writes the detected flow for this repository; `dismiss` keeps
    /// the settings as they are. Either way the card goes.
    pub answer: String,
}

/// How an open run can be ended, as the board's run controls draw it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "RunEndDto.ts"))]
pub struct RunEndDto {
    /// Whether Close run is offered: every task landed or was dropped, and the
    /// work needs no run pull request to carry it.
    pub can_close: bool,
    /// Why closing throws nothing away, when the run's integration branch is
    /// not its base and the answer is not obvious.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub close_note: Option<String>,
    /// What End run (keeping branches) would leave behind, one entry per task.
    /// Empty when there is nothing to leave: Close run is the way to end it.
    #[serde(default)]
    pub leaves: Vec<LeftTaskDto>,
}

/// A task that ending the run now would leave, and the branch that keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "LeftTaskDto.ts"))]
pub struct LeftTaskDto {
    /// The task's id.
    pub task: String,
    /// Where it stands (`working`, `reported`, `integrated`, …).
    pub status: String,
    /// The branch its work sits on; absent when it never started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub branch: Option<String>,
}

/// The run's integration pull request, as the board's "For you" draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "IntegrationPrDto.ts"))]
pub struct IntegrationPrDto {
    /// The branch the pull request merges into.
    pub base: String,
    /// The run's integration branch, which the pull request carries.
    pub branch: String,
    /// How many tasks landed on it.
    pub landed: u32,
    /// The pull request's forge URL, when the forge has one open for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub url: Option<String>,
    /// The head commit the pull request was checked clean and green at, when the
    /// forge said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub head: Option<String>,
    /// What went into it, for the summary the person approves from.
    #[serde(default)]
    pub summary: IntegrationSummaryDto,
}

/// What an integration pull request carries, as its row summarises it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "IntegrationSummaryDto.ts"))]
pub struct IntegrationSummaryDto {
    /// The tasks that landed on the integration branch.
    #[serde(default)]
    pub tasks: Vec<String>,
    /// How many of those tasks had their work reviewed before it landed.
    #[serde(default)]
    pub reviewed: u32,
    /// How many rules a person overrode across the landed tasks.
    #[serde(default)]
    pub overrides: u32,
    /// True when the forge says the pull request is clean and its checks pass
    /// at the head named in `head`.
    #[serde(default)]
    pub checks_passed: bool,
}

/// One space of the sidebar's tree: a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "SpaceDto.ts"))]
pub struct SpaceDto {
    /// Its id, which a task's `space` and an agent's `space` name.
    pub id: String,
    /// The repository folder's name.
    pub name: String,
    /// The repository's path.
    pub folder: String,
    /// The repository's current branch; the run's integration branch when HEAD is
    /// detached, `""` when neither is known.
    pub branch: String,
    /// Herdr's own id for the space this service made or reused for the
    /// repository (named after the folder), so a window can select that real space.
    /// Absent when the host was not asked or has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub herdr_id: Option<String>,
    /// That space's real name in Herdr.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub herdr_name: Option<String>,
}

/// One space as `GET /api/live-agents` lists it: the repository's [`SpaceDto`]
/// plus the repo id the web keys `?repo=` on and what its board counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "LiveSpaceDto.ts"))]
pub struct LiveSpaceDto {
    /// The repository id: the key every `?repo=` route takes. The space `id` is
    /// `sp-<folder name>` and can collide across two folders of one name; this
    /// cannot.
    pub repo: String,
    /// The space's id, which a task's `space` and an agent's `space` name.
    pub id: String,
    /// The repository folder's name, for display.
    pub name: String,
    /// The repository's path.
    pub folder: String,
    /// The repository's current branch; `""` when unknown.
    pub branch: String,
    /// Herdr's own id for the space, when the host has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub herdr_id: Option<String>,
    /// That space's real name in Herdr.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub herdr_name: Option<String>,
    /// How many tasks are working now (derived status `working`).
    pub working: u32,
    /// How many tasks need the person: derived status `needs_you` and marked
    /// `for_you`. A row the coordinator settles itself is not counted.
    pub needs_you: u32,
    /// True when the repository was not read this time and the numbers are its
    /// last known board (or nothing, when it never was read).
    pub stale: bool,
}

/// One task row of `GET /api/live-agents`: enough to name what an agent works
/// on and to say whether the task needs the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "LiveTaskDto.ts"))]
pub struct LiveTaskDto {
    /// Task id.
    pub id: String,
    /// Human-readable title.
    pub title: String,
    /// The space it belongs to (`spaces[].id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub space: Option<String>,
    /// Where it is in its lifecycle, as the log stores it.
    pub status: TaskStatusDto,
    /// The word a person sees for it, and whether it is the person's
    /// (`derived.for_you`).
    pub derived: TaskDerivedDto,
}

/// One repository's board as `GET /api/live-agents` reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "LiveViewDto.ts"))]
pub struct LiveViewDto {
    /// The repository's space (one).
    pub spaces: Vec<LiveSpaceDto>,
    /// The agents the host has for it.
    pub live_agents: Vec<LiveAgentDto>,
    /// Its tasks.
    pub tasks: Vec<LiveTaskDto>,
    /// What each role is called, by role id.
    pub role_titles: std::collections::BTreeMap<String, String>,
}

/// One repository in `GET /api/live-agents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "LiveRepoDto.ts"))]
pub struct LiveRepoDto {
    /// The repository id (`?repo=`).
    pub repo: String,
    /// Its board; `null` when it was never read and is slow: show it as "not
    /// checked", never as "no agents".
    pub view: Option<LiveViewDto>,
    /// True when `view` is the last board rather than this read's.
    pub stale: bool,
}

/// The answer of `GET /api/live-agents`: every repository's agents and needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "LiveAgentsDto.ts"))]
pub struct LiveAgentsDto {
    /// Every repository this service serves.
    pub repos: Vec<LiveRepoDto>,
    /// The version of this answer: send it back as `?since=` (or `If-None-Match`)
    /// to get a `304` while nothing moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub version: Option<String>,
}

/// One repository in `GET /api/repos`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "RepoDto.ts"))]
pub struct RepoDto {
    /// The stable id: the key every `?repo=` route takes.
    pub id: String,
    /// The repository root.
    pub root: String,
    /// The directory whose `changes` file a mod watches.
    pub dir: String,
    /// How many tasks its ledger holds, when readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub tasks: Option<usize>,
    /// The folder's name, for display.
    pub name: String,
    /// The repository's current branch; `""` when unknown (detached, no git).
    pub branch: String,
}

/// The answer of `GET /api/repos`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ReposDto.ts"))]
pub struct ReposDto {
    /// Every repository this service serves.
    pub repos: Vec<RepoDto>,
}

/// One agent the host has: a worker, a reviewer, or the coordinator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "LiveAgentDto.ts"))]
pub struct LiveAgentDto {
    /// The id `GET /api/agents/{id}/output` takes.
    pub id: String,
    /// The space it belongs to (`spaces[].id`).
    pub space: String,
    /// The task it works on; `null` for the coordinator.
    pub task: Option<String>,
    /// `worker`, `reviewer` or `coordinator`.
    pub role: String,
    /// The harness id of its program, e.g. `claude`.
    pub program: String,
    /// `working`, `needs_you`, `idle` or `done`.
    pub state: String,
    /// The host's id for its terminal: a window binds a terminal block to it, the
    /// web app opens a socket on it.
    pub terminal: String,
    /// When it started, ms since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub started_ms: Option<u64>,
    /// When its program ended, when it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub ended_ms: Option<u64>,
    /// When it entered its current state, ms since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub since_ms: Option<u64>,
}

/// What `GET /api/agents/{id}/output` answers: the agent's recent screen.
///
/// It is the read-only fallback for a client that cannot bind a terminal; a
/// finished agent's output stays readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "AgentOutputDto.ts"))]
pub struct AgentOutputDto {
    /// The agent's id.
    pub id: String,
    /// Whether its program is still running.
    pub live: bool,
    /// The last lines of its screen.
    pub text: String,
}

/// What `POST /api/agents/{id}/attach` answers: what to bind a real terminal to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "AgentAttachDto.ts"))]
pub struct AgentAttachDto {
    /// The agent's id.
    pub id: String,
    /// The host's id for its terminal.
    pub terminal: String,
    /// The route that types into it: `GET /api/terminal` with this query.
    pub socket: String,
}

/// What a client learns from `GET /api/health`, before it authenticates.
///
/// `id` is the handshake: a client that read `service.json`'s `port` checks it
/// here before it sends the token, so it never sends a secret to whatever else
/// happens to hold that port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "HealthDto.ts"))]
pub struct HealthDto {
    /// Always true; a failing service does not answer at all.
    pub ok: bool,
    /// The service's identity, as `service.json` records it. Left out for a
    /// caller that is not on loopback: the id is the local handshake's, and a
    /// public caller has no use for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub id: Option<String>,
    /// The service's version.
    pub version: String,
}

/// The body of `POST /api/tasks`.
///
/// It is the person's own `shprd agent task add`, minus the id: a form on a
/// board asks for a title, a scope and an acceptance line, and the service names
/// the task from the title (see [`crate::tasks::task_id`]). A caller that does
/// have an id — a script porting a plan — sends it and the service keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "NewTaskDto.ts"))]
pub struct NewTaskDto {
    /// The id to store it under, when the caller has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub id: Option<String>,
    /// One-line title.
    pub title: String,
    /// Repo-relative paths the task may change.
    #[serde(default)]
    pub scope: Vec<String>,
    /// What must be true when the task is done.
    #[serde(default)]
    pub acceptance: Vec<String>,
    /// Free-form tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Skills the agent is told to load.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Tasks that must be integrated first.
    #[serde(default)]
    pub deps: Vec<String>,
    /// Add the task and start it. Left out it is `true`, as `shprd agent task
    /// add` does without `--queue`; `false` only queues it, and nothing starts
    /// it until a person presses Start on its row.
    #[serde(default = "yes")]
    pub start: bool,
    /// What the task is for. Left out it is a code task; `research` and `chat`
    /// change no code, run no checks, are not reviewed and land nothing.
    #[serde(default)]
    pub mode: TaskModeDto,
}

/// The body of `POST /api/agents`: the program to start in a new tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "AgentOpenDto.ts"))]
pub struct AgentOpenDto {
    /// The harness id to start, e.g. `claude`.
    pub program: String,
    /// The space the tab opens in: the one the window is showing. Left out, the
    /// tab opens in the repository's own space.
    #[serde(default)]
    pub space: Option<String>,
}

/// The tab `POST /api/agents` opened.
///
/// It is what a client needs to select the tab it just asked for: the host's own
/// id, and the words the tab is named with. It is [`AgentDto`]'s tab counterpart,
/// not the same thing: that one is the run's record of an agent, this one is a
/// host tab that runs one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "AgentTabDto.ts"))]
pub struct AgentTabDto {
    /// The harness id that was started, e.g. `claude`.
    pub program: String,
    /// The words the tab is named with, from the harness table.
    pub name: String,
    /// The host's id for the new tab.
    pub tab: String,
}

/// One file a task's branch changed, with its line counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "FileChangeDto.ts"))]
pub struct FileChangeDto {
    /// The path, repo-relative.
    pub path: String,
    /// Lines added.
    pub added: u64,
    /// Lines deleted.
    pub deleted: u64,
    /// True when git counted no lines: the file is binary.
    pub binary: bool,
}

/// One commit on a task's branch: its short hash and its subject line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "CommitDto.ts"))]
pub struct CommitDto {
    /// The abbreviated hash.
    pub sha: String,
    /// The first line of the message.
    pub subject: String,
}

/// What `GET /api/tasks/{id}/changes` answers with.
///
/// It is the task's branch against its base, read from the merge base, so the
/// numbers are the work the task did rather than everything its base moved
/// since. The accept card draws it as a count line and a list of paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "TaskChangesDto.ts"))]
pub struct TaskChangesDto {
    /// The task the changes belong to.
    pub task: String,
    /// The branch its work lands on, as the run records it.
    pub base: String,
    /// The branch the task's attempt committed on.
    pub branch: String,
    /// The commit both branches meet at: what the diff is taken from.
    pub merge_base: String,
    /// How many commits the task's branch holds past the merge base.
    pub commit_count: u64,
    /// The newest of them, newest first, at most [`COMMITS_LISTED`] (the card
    /// says "And N more" for the rest).
    pub commits: Vec<CommitDto>,
    /// Every changed file, in git's order.
    pub files: Vec<FileChangeDto>,
    /// Lines added across every file.
    pub added: u64,
    /// Lines deleted across every file.
    pub deleted: u64,
    /// The protected paths the task changed without declaring them, sorted.
    /// The card draws them as one "Touches protected paths: …" line; empty
    /// when nothing is flagged.
    #[serde(default)]
    pub protected: Vec<String>,
}

/// How many commits `GET /api/tasks/{id}/changes` names; the count covers all.
pub const COMMITS_LISTED: usize = 5;

/// One event's footprint, as change notifications carry it.
///
/// The change channel carries only what tells a client whether it must refetch
/// the snapshot: the position, the kind, and the task if the event named one.
/// A client that needs the payload reads the snapshot or the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "EventNoticeDto.ts"))]
pub struct EventNoticeDto {
    /// The event's position in the log.
    pub seq: u64,
    /// When it was appended, ms since the Unix epoch.
    pub at_ms: u64,
    /// The event's kind, e.g. `task_added`.
    pub kind: String,
    /// The task it named, when it named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub task: Option<String>,
}

/// What `GET /api/changes` and the WebSocket answer with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChangeDto.ts"))]
pub struct ChangeDto {
    /// The log's last sequence after the change.
    pub seq: u64,
    /// Every event after the sequence the client asked from.
    pub events: Vec<EventNoticeDto>,
}

/// One action a client may post to `POST /api/action`.
///
/// It is one closed union: a kind the service does not know is refused, so a
/// client can never reach past the verbs the CLI already has. The handler does
/// not implement any of them itself — `actions` does, against the same fold and
/// log the CLI writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "Action.ts"))]
pub enum Action {
    /// Add a task to the run plan, as `shprd agent task add` does.
    ///
    /// Spelled `task.add`; [`Action::from_value`] accepts `task_add` too,
    /// because a JSON client and the Rust type would otherwise disagree about
    /// one separator.
    #[serde(rename = "task.add")]
    TaskAdd {
        /// Task id, e.g. `M1.6`. Left out, the service assigns the next free
        /// `T<n>` and the reply's `task` carries it.
        #[serde(default)]
        #[cfg_attr(feature = "export-ts", ts(optional))]
        task: Option<String>,
        /// One-line title.
        title: String,
        /// Repo-relative path the task may change.
        #[serde(default)]
        scope: Vec<String>,
        /// What must be true when the task is done.
        #[serde(default)]
        acceptance: Vec<String>,
        /// Free-form tag.
        #[serde(default)]
        tags: Vec<String>,
        /// Skill the agent must load.
        #[serde(default)]
        skills: Vec<String>,
        /// Task that must land first.
        #[serde(default)]
        deps: Vec<String>,
        /// Add the task and start it; left out, the task is only queued.
        #[serde(default)]
        start: bool,
        /// What the task is for; left out, a code task.
        #[serde(default)]
        mode: TaskModeDto,
    },
    /// Record a short progress line for a task, as `shprd task status` does.
    ///
    /// It appends a `TaskStatus` event under the log's lock — several workers
    /// may record one at a time — and the line is trimmed and capped by the
    /// writer, so a pasted agent message never becomes an event. Spelled
    /// `task.status`, with `task_status` accepted.
    #[serde(rename = "task.status")]
    TaskStatus {
        /// The task.
        task: String,
        /// One short line saying where the work stands; capped at 40
        /// characters.
        msg: String,
        /// How far along the task is, from 0 to 100.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "export-ts", ts(optional))]
        progress: Option<u8>,
    },
    /// Start a task's first attempt, as `shprd agent spawn --task` does.
    ///
    /// The spawn belongs to the binary — it writes a brief, makes a worktree
    /// and opens a tab — so the service calls that same path. The transition
    /// rules decide whether a start is allowed: only a queued or failed task
    /// with its dependencies landed may have one.
    #[serde(rename = "task.start")]
    TaskStart {
        /// The task to start.
        task: String,
    },
    /// Start another attempt at a task, as a send-back does.
    ///
    /// It is the same spawn path a start uses, so the new attempt's brief
    /// carries the failed review's findings exactly as the engine's own
    /// send-back does. The rules refuse it while the task is not in a state
    /// where a new attempt is the answer.
    #[serde(rename = "task.retry")]
    TaskRetry {
        /// The task to try again.
        task: String,
    },
    /// Stop the agent working on a task, by closing its space on the host.
    ///
    /// The space is closed first — a host that refuses refuses the whole stop,
    /// and nothing is written — and then the attempt is recorded as stopped. The
    /// task reads *Needs you · Agent stopped* and `task.retry` starts a new
    /// attempt, which is Shepherdr's rule for a task whose agent went away (M7a
    /// §5). A stop of a task nobody started, or a second stop of the same
    /// attempt, is refused with its reason. A service started without a host
    /// refuses it.
    #[serde(rename = "task.stop")]
    TaskStop {
        /// The task whose agent should stop.
        task: String,
    },
    /// Move a handed-in task back to Working, as `shprd task reopen` does.
    ///
    /// The recovery for a task stuck at Reported or Passed: the same attempt
    /// and worktree stay, the attempt's hand-in and review are cleared, and the
    /// worker can hand in again. It is the person's verb alone; a task in any
    /// other status is refused with its reason.
    #[serde(rename = "task.reopen")]
    TaskReopen {
        /// The task to reopen.
        task: String,
    },
    /// Drop a task, as `shprd drop` does.
    ///
    /// It is the person's decision that the task will not be done, and it is
    /// what unblocks a run held by work nobody will finish. The reason is
    /// required: it is what the run's pull request lists under `## Dropped`.
    /// Nothing is deleted — the branch stays — and the rules refuse a task that
    /// already landed or was already dropped.
    #[serde(rename = "task.drop")]
    TaskDrop {
        /// The task to drop.
        task: String,
        /// Why the person decided against it.
        reason: String,
    },
    /// Drop several tasks at once, with one reason: a fresh start without
    /// dropping an earlier run's leftovers one by one.
    ///
    /// Each task is dropped exactly as `task.drop` would drop it, and the rules
    /// still refuse one that already landed or was dropped: such a task (and an
    /// unknown id) is skipped and named in the reply's `skipped`, and the rest
    /// are dropped. Nothing is deleted. It is destructive on the same terms as
    /// `task.drop`.
    #[serde(rename = "task.drop_many")]
    TaskDropMany {
        /// The tasks to drop.
        tasks: Vec<String>,
        /// Why the person decided against them, listed under `## Dropped`.
        reason: String,
    },
    /// Accept a task's work at the head its branch is at, as `shprd approve`
    /// does for a task.
    ///
    /// A solo maintainer cannot approve their own pull request on a forge, so
    /// the approval is recorded in the log, pinned to the commit it was given
    /// for. No task waits for one any more: a reviewed task lands by itself once
    /// its checks pass, so the service refuses this action wherever the engine
    /// lands the task itself, rather than recording a decision nothing waits on.
    #[serde(rename = "task.accept")]
    TaskAccept {
        /// The task to accept.
        task: String,
    },
    /// Dismiss a card: remove it from the needs and from its task's reason.
    ///
    /// `seq` is the card's sequence number (`NeedDto.seq`). Only a person may
    /// dismiss; an unknown `seq` is refused with a plain reason. Spelled
    /// `need.dismiss`, with `need_dismiss` accepted.
    #[serde(rename = "need.dismiss")]
    NeedDismiss {
        /// The card's sequence number.
        seq: u64,
    },
    /// Deliver a task's brief to its agent again, for a card that says the first
    /// delivery was lost (`brief not delivered`).
    ///
    /// It types the latest attempt's brief into the agent's terminal, as
    /// `shprd agent prompt --task <id> "$(cat <brief>)"` does, and records a
    /// progress line so the card clears. A task with no agent to type into, or a
    /// service without a host, refuses it with the reason.
    #[serde(rename = "task.resend_brief")]
    TaskResendBrief {
        /// The task whose brief should be delivered again.
        task: String,
    },
    /// Close a task's reviewer and start its review again (SHPR-83).
    ///
    /// It is what `shprd agent review --task <id> --again` does, for the card a
    /// review that could not start leaves ("review kickoff not delivered"): the
    /// person presses Retry review and never types the verb.
    #[serde(rename = "task.review_again")]
    TaskReviewAgain {
        /// The task whose review should start again.
        task: String,
    },
    /// Override the integrate-after-failed-gate rule for a task, as `shprd override` does.
    ///
    /// The person's word that a task whose gate failed may land anyway. The rules
    /// decide (human only, a known rule, a reason); a refusal is shown on the card.
    #[serde(rename = "task.override")]
    TaskOverride {
        /// The task whose failed gate is overridden.
        task: String,
        /// Why the person lets it land.
        reason: String,
    },
    /// Mark an agent usable again after it ran dry, as `shprd readmit` does.
    #[serde(rename = "agent.readmit")]
    AgentReadmit {
        /// The agent (a program, or `program/model`).
        agent: String,
        /// Why it can be used again.
        reason: String,
    },
    /// Merge the base branch into the integration worktree, as `shprd sync` does.
    ///
    /// It runs the binary's own verb, so a service without one refuses with
    /// the reason.
    #[serde(rename = "run.sync")]
    RunSync {},
    /// Start a run from the board, as `shprd run start` does at a terminal.
    ///
    /// The service cuts `integration/<run>` from the current
    /// `tasks.release_target` (the checked-out branch when none is set), pushes
    /// it, and starts the run with its base and integration both on that
    /// branch. The click is the person's confirm: the run's first event is
    /// recorded as theirs. Refused while a run is open.
    #[serde(rename = "run.start")]
    RunStart {
        /// The run id to use; left out, the service proposes `r<seconds>`.
        #[serde(default)]
        #[cfg_attr(feature = "export-ts", ts(optional))]
        run_id: Option<String>,
    },
    /// Close the run once its work is done, as `shprd run close` does: every
    /// task landed or dropped and nothing left to merge. It throws nothing
    /// away, so it needs no `--abandon`; a run with work left is refused with
    /// the tasks named. The click is the person's confirm.
    #[serde(rename = "run.close")]
    RunClose {},
    /// Approve and merge the run's integration pull request from the board: an
    /// approving review with the person's own forge sign-in when the forge
    /// allows one (it does not for a pull request that sign-in opened, which
    /// then merges without a review), then the merge, only once the pull
    /// request is clean and green at `head`, the commit the person saw. Never
    /// available to an agent: no verb, and the HTTP door needs the person's proof.
    #[serde(rename = "run.approve_pr")]
    RunApprovePr {
        /// The head commit the card was checked at; the merge is refused if the
        /// pull request has moved since.
        head: String,
    },
    /// End the run keeping the branches of its unfinished tasks, as `shprd run
    /// end` does. `tasks` are the tasks the person saw named in the confirm: if
    /// the run's unfinished work has changed since, it is refused and nothing
    /// is ended. The click is the person's confirm, in place of a terminal's.
    #[serde(rename = "run.end")]
    RunEnd {
        /// The tasks the confirm named as left behind.
        tasks: Vec<String>,
    },
    /// Pause the run: the engine starts no new task and lands nothing until it
    /// is resumed. Running workers keep their work and reviews in flight may
    /// finish. Recorded as the person's, as `shprd run pause` does.
    #[serde(rename = "run.pause")]
    RunPause {},
    /// Resume a paused run, as `shprd run resume` does.
    #[serde(rename = "run.resume")]
    RunResume {},
}

impl Action {
    /// Every kind this envelope accepts, so a client that names another one is
    /// told which ones exist instead of getting a parse error.
    ///
    /// Keep it beside the enum: `every_action_kind_is_listed` fails when a
    /// variant is added without its kind.
    pub const KINDS: &'static [&'static str] = &[
        "task.add",
        "task_add",
        "task.status",
        "task_status",
        "task.start",
        "task_start",
        "task.retry",
        "task_retry",
        "task.stop",
        "task_stop",
        "task.reopen",
        "task_reopen",
        "task.drop",
        "task_drop",
        "task.drop_many",
        "task_drop_many",
        "task.accept",
        "task_accept",
        "task.resend_brief",
        "task_resend_brief",
        "task.review_again",
        "task_review_again",
        "need.dismiss",
        "need_dismiss",
        "task.override",
        "task_override",
        "agent.readmit",
        "agent_readmit",
        "run.sync",
        "run_sync",
        "run.start",
        "run_start",
        "run.close",
        "run_close",
        "run.end",
        "run_end",
        "run.approve_pr",
        "run_approve_pr",
        "run.pause",
        "run_pause",
        "run.resume",
        "run_resume",
    ];

    /// Whether this action undoes something a person cannot get back, or lands
    /// work.
    ///
    /// Through the session door these need a password entered in the last five
    /// minutes ([`crate::remote`]); the loopback token door is exempt because the
    /// token is already local. Dropping a task, accepting one (which merges
    /// its work), starting, stopping, retrying, reopening, re-sending a brief,
    /// asking for a new review, readmitting an agent, adding a task (the pass starts it by itself) and syncing the run all count; "stop everything" joins them when its action
    /// exists. It is one place so the rule cannot drift.
    pub fn is_destructive(&self) -> bool {
        matches!(
            self,
            Self::TaskAdd { .. }
                | Self::RunSync { .. }
                | Self::RunStart { .. }
                | Self::RunClose { .. }
                | Self::RunEnd { .. }
                | Self::RunApprovePr { .. }
                | Self::TaskDrop { .. }
                | Self::TaskDropMany { .. }
                | Self::TaskAccept { .. }
                | Self::TaskOverride { .. }
                | Self::TaskStart { .. }
                | Self::TaskStop { .. }
                | Self::TaskRetry { .. }
                | Self::TaskResendBrief { .. }
                | Self::TaskReviewAgain { .. }
                | Self::TaskReopen { .. }
                | Self::AgentReadmit { .. }
        )
    }

    /// The action's kind, as the envelope spells it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::TaskAdd { .. } => "task.add",
            Self::TaskStatus { .. } => "task.status",
            Self::TaskStart { .. } => "task.start",
            Self::TaskRetry { .. } => "task.retry",
            Self::TaskStop { .. } => "task.stop",
            Self::TaskReopen { .. } => "task.reopen",
            Self::TaskDrop { .. } => "task.drop",
            Self::TaskDropMany { .. } => "task.drop_many",
            Self::TaskAccept { .. } => "task.accept",
            Self::TaskResendBrief { .. } => "task.resend_brief",
            Self::TaskReviewAgain { .. } => "task.review_again",
            Self::NeedDismiss { .. } => "need.dismiss",
            Self::TaskOverride { .. } => "task.override",
            Self::AgentReadmit { .. } => "agent.readmit",
            Self::RunSync { .. } => "run.sync",
            Self::RunStart { .. } => "run.start",
            Self::RunClose { .. } => "run.close",
            Self::RunEnd { .. } => "run.end",
            Self::RunApprovePr { .. } => "run.approve_pr",
            Self::RunPause { .. } => "run.pause",
            Self::RunResume { .. } => "run.resume",
        }
    }

    /// Parses one envelope, accepting the snake_case spelling of its kind too.
    ///
    /// The brief spells the actions `task.add` and `task.status`; a Rust client
    /// shaped by the type's variants writes `task_add`. Both are the same
    /// action, and serde has no alias that its own derive and ts-rs both read
    /// without warning, so the one substitution lives here.
    pub fn from_value(mut value: serde_json::Value) -> Result<Self, serde_json::Error> {
        if let Some(kind) = value.get("kind").and_then(serde_json::Value::as_str) {
            let canonical = match kind {
                "task_add" => Some("task.add"),
                "task_status" => Some("task.status"),
                "task_start" => Some("task.start"),
                "task_retry" => Some("task.retry"),
                "task_stop" => Some("task.stop"),
                "task_reopen" => Some("task.reopen"),
                "task_drop" => Some("task.drop"),
                "task_drop_many" => Some("task.drop_many"),
                "task_accept" => Some("task.accept"),
                "task_resend_brief" => Some("task.resend_brief"),
                "task_review_again" => Some("task.review_again"),
                "need_dismiss" => Some("need.dismiss"),
                "task_override" => Some("task.override"),
                "agent_readmit" => Some("agent.readmit"),
                "run_sync" => Some("run.sync"),
                "run_start" => Some("run.start"),
                "run_close" => Some("run.close"),
                "run_end" => Some("run.end"),
                "run_approve_pr" => Some("run.approve_pr"),
                "run_pause" => Some("run.pause"),
                "run_resume" => Some("run.resume"),
                _ => None,
            };
            if let (Some(canonical), Some(object)) = (canonical, value.as_object_mut()) {
                object.insert(
                    "kind".to_string(),
                    serde_json::Value::String(canonical.to_string()),
                );
            }
        }
        serde_json::from_value(value)
    }
}

/// What a successful action answers with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ActionReply.ts"))]
pub struct ActionReply {
    /// True; a refused action answers with [`ErrorBody`] and a failure status.
    pub ok: bool,
    /// The log's sequence after the action.
    pub seq: u64,
    /// The task the action was about, folded as it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub task: Option<TaskDto>,
    /// The tasks a `task.drop_many` dropped, in the order asked.
    #[serde(default)]
    pub dropped: Vec<String>,
    /// The tasks a `task.drop_many` left alone, each with the rule's reason.
    #[serde(default)]
    pub skipped: Vec<String>,
}

/// Why a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "ErrorCode.ts"))]
pub enum ErrorCode {
    /// The token was missing or wrong.
    Unauthorized,
    /// The request came from another origin.
    CrossOrigin,
    /// The request was addressed to a name this service does not answer to.
    WrongHost,
    /// A rate limit refused the request; `Retry-After` says when to try again.
    TooManyRequests,
    /// A destructive action needs the password entered again.
    Reauth,
    /// A write did not carry `x-shprd: 1`.
    MissingHeader,
    /// The body was not a well-formed request.
    BadRequest,
    /// The action's kind is not one this service knows.
    UnknownAction,
    /// The task the request named does not exist.
    UnknownTask,
    /// The path is not one this service serves.
    NotFound,
    /// A transition rule refused the action; nothing was written.
    Refused,
    /// The event log could not be read or written.
    Ledger,
    /// The agent's terminal waits on a question: answer it before sending.
    QuestionWaiting,
    /// Anything else.
    Internal,
}

/// The body of every refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ErrorBody.ts"))]
pub struct ErrorBody {
    /// Why the request was refused.
    pub code: ErrorCode,
    /// One line a human can act on.
    pub message: String,
}

/// One message the WebSocket pushes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "WsMessage.ts"))]
pub enum WsMessage {
    /// The first message on every socket: who this is, and where the log is.
    Hello {
        /// The service's identity.
        id: String,
        /// The service's version.
        version: String,
        /// The log's last sequence at connect time.
        seq: u64,
    },
    /// New events were appended since the last message.
    Change {
        /// The change itself, the same shape `GET /api/changes` answers with.
        change: ChangeDto,
    },
    /// An answer to a client's `{"type":"ping"}`.
    Pong {
        /// The value the ping carried, echoed back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "export-ts", ts(optional))]
        at: Option<i64>,
    },
}

/// One message a client may send on the WebSocket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "ClientMessage.ts"))]
pub enum ClientMessage {
    /// Ask for a [`WsMessage::Pong`]; also a liveness check.
    Ping {
        /// A value to echo back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "export-ts", ts(optional))]
        at: Option<i64>,
    },
}

/// One message the terminal socket pushes (`GET /api/terminal`).
///
/// The page watches a pane: the service reads the pane's screen and pushes it
/// whole the first time (and after a `resync`), then only what changed. Nothing
/// here resizes the pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "TerminalServerMsg.ts"))]
pub enum TerminalServerMsg {
    /// The first message: which pane this socket is attached to.
    Hello {
        /// The space the pane is in: `coordinator` or a task id.
        space: String,
        /// The host's own id for the pane.
        pane: String,
    },
    /// The pane's screen, whole, because it changed.
    Screen {
        /// The screen as the host renders it, trailing blanks trimmed.
        text: String,
        /// Counts the screens sent on this socket.
        seq: u64,
        /// True when the screen was longer than the cap and its start was cut.
        cut: bool,
    },
    /// What changed since the screen with sequence `base`, as a line edit: the
    /// page drops `drop` lines from the top of its copy, keeps the next `keep`
    /// lines, and replaces everything after them with `text` (lines joined by
    /// `\n`, never empty). A page whose last screen is not `base` sends
    /// `resync` and waits for a whole `screen`.
    Delta {
        /// The lines of `text`, joined by `\n`.
        text: String,
        /// Counts the screens and deltas sent on this socket.
        seq: u64,
        /// The `seq` of the message this one applies to.
        base: u64,
        /// How many lines scrolled off the top since `base`.
        drop: u32,
        /// How many lines after those stay as they were.
        keep: u32,
    },
    /// Input is open: the first `input_open` was accepted.
    InputReady,
    /// A message was refused; the socket stays open.
    Notice {
        /// One line for the person.
        message: String,
    },
    /// The pane is gone; the socket closes after this.
    Ended {
        /// Why the service stopped watching.
        reason: String,
    },
    /// An answer to a client's `{"type":"ping"}`.
    Pong,
}

/// One message a client may send on the terminal socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "TerminalClientMsg.ts"))]
pub enum TerminalClientMsg {
    /// Ask to type. A socket only watches until this is sent (once, on the
    /// first key the person presses).
    InputOpen,
    /// Text typed into the pane without pressing enter.
    Input {
        /// The text, at most 16 KiB.
        data: String,
    },
    /// One named key: `enter`, `esc`, `tab`, `up`, `down`, `left`, `right`,
    /// `pageup`, `pagedown`, `backspace`, `delete`, `home`, `end`, `ctrl+c`.
    Key {
        /// The key's word.
        key: String,
    },
    /// A liveness check; answered with `pong`.
    Ping,
    /// The page lost track of the screen (a gap): send the whole screen again.
    Resync,
}

/// The layer one settings value came from, nearest first.
///
/// The same names `shprd settings show` prints: `task`, `repo_entry`, `you`,
/// `legacy`, `repo_file` and `built_in`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "SettingsSourceDto.ts"))]
pub enum SettingsSourceDto {
    /// The task's own record.
    Task,
    /// The person's entry for this repository.
    RepoEntry,
    /// The person's own defaults.
    You,
    /// The keys the person's pre-M9 `config.toml` still sets.
    Legacy,
    /// The repository's committed `.shprd/settings.toml`.
    RepoFile,
    /// The values shprd ships.
    BuiltIn,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

/// One settings key, its value and the layer it came from.
///
/// `value` is a string, a number, a boolean or a list of strings, as the key
/// takes; both it and `source` are `null` when nothing sets the key, because a
/// settings page has to draw an unset field too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "SettingsValueDto.ts"))]
pub struct SettingsValueDto {
    /// The key's canonical dotted name, e.g. `roles.worker.agent`.
    pub key: String,
    /// The value, or `null` when nothing sets it.
    #[cfg_attr(
        feature = "export-ts",
        ts(type = "string | number | boolean | Array<string> | null")
    )]
    pub value: Option<Value>,
    /// The layer that set it, or `null`.
    pub source: Option<SettingsSourceDto>,
    /// On a row this repository's entry sets, the person's own value for the
    /// key underneath it, when they set one.
    ///
    /// Clearing the repository's value lets this one through, so a client that
    /// clears a key in "this repo" (a program switch clearing the old program's
    /// model) can tell the key will not be left unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        feature = "export-ts",
        ts(optional, type = "string | number | boolean | Array<string>")
    )]
    pub yours: Option<Value>,
}

/// Every setting the service resolved, with where each value came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "SettingsDto.ts"))]
pub struct SettingsDto {
    /// The name this repository's entry is keyed by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub repo: Option<String>,
    /// Every key, in the order a settings page draws them.
    pub values: Vec<SettingsValueDto>,
    /// What is wrong with the resolved roles, if anything.
    ///
    /// Reading never refuses: a pair of settings that would not work is
    /// reported here so the page can show it. A write of one is refused.
    pub problems: Vec<String>,
    /// Why the roles could not be checked at all, when they could not.
    ///
    /// An empty `problems` list and an unchecked one must not look alike: a
    /// service with no harness data directory cannot tell whether a reviewer is
    /// another vendor, so it says so here rather than showing a clean bill of
    /// health.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub not_checked: Option<String>,
}

/// One write to the settings.
///
/// A body without `value` removes the key, so it inherits again. `for_repo`
/// writes this repository's entry instead of the person's own defaults. A
/// repository's committed file is never written through the API: changing it is
/// a commit in that repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "SettingsPutDto.ts"))]
pub struct SettingsPutDto {
    /// The key to write, e.g. `tasks.must_fix`.
    pub key: String,
    /// The value to store, or absent to remove the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    #[cfg_attr(
        feature = "export-ts",
        ts(type = "string | number | boolean | Array<string>")
    )]
    pub value: Option<Value>,
    /// Write this repository's entry instead of the person's own defaults.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub for_repo: bool,
    /// More keys written to the same layer in the same write, in order, judged
    /// together with `key`: a program and the values it takes, which no one-key
    /// write can reach when each alone does not fit the other.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<SettingsAlsoDto>,
}

/// One more key of a [`SettingsPutDto`] write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "SettingsAlsoDto.ts"))]
pub struct SettingsAlsoDto {
    /// The key to write.
    pub key: String,
    /// The value to store, or absent to remove the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    #[cfg_attr(
        feature = "export-ts",
        ts(type = "string | number | boolean | Array<string>")
    )]
    pub value: Option<Value>,
}

/// One prompt, as the file on this machine holds it.
///
/// `state` says whether the file is exactly the words this build ships
/// (`default`) or the person's own (`edited`); `path` is the file an editor
/// opens, and `text` is what an agent is given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "PromptDto.ts"))]
pub struct PromptDto {
    /// The id the prompt is stored under.
    pub id: String,
    /// The file it lives in.
    pub path: String,
    /// Its words.
    pub text: String,
    /// Whether the file is the shipped default or the person's own words.
    pub state: PromptStateDto,
}

/// Whether one prompt file is the shipped default or the person's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "PromptStateDto.ts"))]
pub enum PromptStateDto {
    /// The file holds exactly the words this build ships.
    Default,
    /// The file holds the person's own words, or an older build's untracked
    /// default.
    Edited,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

/// One prompt write: the words to store over the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "PromptPutDto.ts"))]
pub struct PromptPutDto {
    /// The role's standing words, exactly as they should be stored.
    pub text: String,
}

/// One prompt in the templates page's list: its identity, its file and whether
/// it is the person's own.
///
/// The words themselves are not in the list — four prompts' standing text is a
/// lot to send for a page that shows one at a time — so a client reads the one
/// it opens with [`PromptDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "PromptSummaryDto.ts"))]
pub struct PromptSummaryDto {
    /// The id it is stored under.
    pub id: String,
    /// One line about the role, when this build ships this prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub about: Option<String>,
    /// The file it lives in.
    pub path: String,
    /// Whether the file is the shipped default or the person's own words, when
    /// it could be read at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub state: Option<PromptStateDto>,
    /// Whether this build ships a prompt under this id.
    pub shipped: bool,
    /// Why the file cannot be used, when it cannot: a person's own file is never
    /// dropped from the list without a word about why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub problem: Option<String>,
}

/// What `GET /api/prompts` answers with: every prompt this machine has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "PromptListDto.ts"))]
pub struct PromptListDto {
    /// The prompts, the shipped ones first, then the person's own by id.
    pub prompts: Vec<PromptSummaryDto>,
}

/// One program a role may run, with what its catalog and harness table say it
/// takes.
///
/// It is the picker's data, served by the service for the same reason the
/// settings are: the mod has no data directory of its own, and a picker that
/// guessed at a program's models would offer ones it cannot run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ProgramDto.ts"))]
pub struct ProgramDto {
    /// The harness id, e.g. `claude`.
    pub id: String,
    /// The words a person sees, e.g. Claude Code.
    pub name: String,
    /// Whether the CLI is on this machine's `PATH`.
    ///
    /// It is a fact about the machine, asked here because the mod has no
    /// environment of its own ([`shprd_agents::detect::find_binary`]). A menu
    /// that would start a program dims the ones it cannot find; a service that
    /// was told no `PATH` answers `false` rather than guessing.
    pub installed: bool,
    /// The command that signs the CLI in, e.g. `claude auth login`, for a
    /// "Sign in" button that opens a pane running it. Absent when the harness
    /// table names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub signin_hint: Option<String>,
    /// The vendor that ships the CLI, e.g. `anthropic`.
    pub vendor: String,
    /// Whether the CLI runs other vendors' models, so a model names its own.
    pub multi_model: bool,
    /// Whether a model must name its provider too, as `pi` requires.
    pub needs_provider: bool,
    /// The models its catalog lists, in the catalog's order.
    pub models: Vec<ModelChoiceDto>,
    /// Where the models came from, so a picker can say why a list is short.
    pub models_source: ModelsSourceDto,
    /// Why there are no models, when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub models_note: Option<String>,
    /// The effort levels the program takes overall, lowest first.
    pub efforts: Vec<String>,
    /// Whether the program has a fast (higher-priority) mode.
    pub fast: bool,
    /// The access modes it offers, in the order its harness table lists them.
    pub permissions: Vec<PermissionDto>,
    /// The access mode a role gets when it names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub default_permission: Option<String>,
    /// The access mode a reviewer runs in, when the program has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub readonly_permission: Option<String>,
    /// This program's own mode for another program's, keyed `<program>:<mode>`
    /// (`claude:plan` → `read-only`), so a switch carries the choice over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub permission_across: Option<std::collections::BTreeMap<String, String>>,
}

/// One model a program's catalog lists, with the levels it takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ModelChoiceDto.ts"))]
pub struct ModelChoiceDto {
    /// The name the program's model flag takes.
    pub id: String,
    /// The words a person sees; the id when the catalog names no other.
    pub name: String,
    /// The effort levels this model takes, lowest first.
    pub efforts: Vec<String>,
    /// The level it starts at when a role names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub default_effort: Option<String>,
    /// Whether the model has a speed tier of its own.
    pub fast: bool,
    /// Whose model it is: the family of the model for a program that runs
    /// several vendors' models (`pi`), else the program's own vendor. Absent
    /// when no family claims it. The cross-vendor rule reads this, so a
    /// picker can choose a default that does not break it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub vendor: Option<String>,
}

/// One access mode a program offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "PermissionDto.ts"))]
pub struct PermissionDto {
    /// The program's own word for the mode, e.g. `auto`.
    pub id: String,
    /// The words a person sees, e.g. `Auto`.
    pub label: String,
}

/// Where a program's model list came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "ModelsSourceDto.ts"))]
pub enum ModelsSourceDto {
    /// A static list in the shipped data, e.g. `data/models/claude.toml`.
    Static,
    /// The program's own list command, read for this answer.
    Command,
    /// The program names no model list at all.
    None,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

/// What `GET /api/roster` answers with: the programs a role may run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "RosterDto.ts"))]
pub struct RosterDto {
    /// One entry per `data/harness/*.toml`.
    pub programs: Vec<ProgramDto>,
    /// Why there are no programs, when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub note: Option<String>,
}

/// What one write did, and the settings as they now resolve.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "SettingsWriteDto.ts"))]
pub struct SettingsWriteDto {
    /// What happened to the key.
    pub outcome: SettingsOutcomeDto,
    /// The settings, resolved after the write.
    pub settings: SettingsDto,
}

/// One message of a space's conversation, as a panel draws it.
///
/// It is [`shprd_agents::transcript::Message`] with a JSON spelling: the role is
/// the word `user` or `assistant`, and each tool the agent ran is beside its
/// words rather than a row of its own, because a person reads what the agent
/// said and only glances at what it ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatMessageDto.ts"))]
pub struct ChatMessageDto {
    /// Who said it: `user` or `assistant`.
    pub role: String,
    /// The words, with a program's own markup removed. Empty for a message that
    /// is tool calls only, which is what Codex records for a call.
    pub text: String,
    /// The tools the agent ran as part of this reply, in order.
    pub tools: Vec<ChatToolDto>,
    /// When the program recorded it, in ms since the epoch, when it did.
    pub at_ms: Option<i64>,
    /// The files the person attached to a `user` message, as absolute paths in
    /// the order they were sent. The words above never name them: a client
    /// draws one chip per path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "export-ts", ts(optional = nullable))]
    pub attachments: Vec<String>,
}

/// One tool call, summarised to what a chat row shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatToolDto.ts"))]
pub struct ChatToolDto {
    /// The program's own name for the tool, e.g. `Bash`.
    pub name: String,
    /// One line of what it ran or read, already cut short.
    pub summary: String,
}

/// One page of a space's conversation, and where to ask from next.
///
/// `cursor` is opaque to a client: it names the session and how far into it the
/// page reached, so a client that polls with the last cursor it was given sees
/// each message once. A cursor from another session (the agent started a new
/// one) answers the newest page of the new session.
///
/// A read with no cursor answers the *newest* messages, `cursor` to follow
/// forward and `older` to go back for earlier history (`before=` on the
/// request).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatDto.ts"))]
pub struct ChatDto {
    /// The space asked about: `coordinator`, or a task's id.
    pub space: String,
    /// The program whose record was read, when the service knows it.
    pub program: Option<String>,
    /// The session that was read, when there was one.
    pub session: Option<String>,
    /// The messages after the client's cursor, oldest first.
    pub messages: Vec<ChatMessageDto>,
    /// Where to ask from next.
    pub cursor: String,
    /// Whether the record has more to give: ask again at once with `cursor`.
    pub more: bool,
    /// Where to ask (as `before`) for the messages written before this page, when
    /// the page does not start at the record's start. Only a first read (and a
    /// read with `before`) names one.
    pub older: Option<String>,
    /// Why the page is empty, in words a panel shows, when it is.
    pub note: Option<String>,
    /// The dialog the agent's terminal is waiting on, when it is: the chat shows
    /// each of its questions as a card and answers them with `POST /api/chat/answer`.
    pub question: Option<ChatQuestionDto>,
    /// A message that failed delivery after the send had already been accepted,
    /// in words, said once on the next page. It is its own field, not the
    /// `note`, because a chat that has messages never shows the note.
    pub failure: Option<String>,
}

/// One choice of a waiting question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatOptionDto.ts"))]
pub struct ChatOptionDto {
    /// The choice as the dialog shows it.
    pub label: String,
    /// What choosing it means; empty when the dialog gives none.
    pub description: String,
    /// The preview the dialog shows with this choice, as written; empty when it
    /// has none.
    pub preview: String,
}

/// One question of a waiting dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatQuestionItemDto.ts"))]
pub struct ChatQuestionItemDto {
    /// The short tag over the question; empty when there is none.
    pub header: String,
    /// The question.
    pub question: String,
    /// The choices, in the order the dialog numbers them.
    pub options: Vec<ChatOptionDto>,
    /// Whether the dialog takes more than one choice for this question.
    pub multi_select: bool,
}

/// The dialog an agent's terminal is waiting on: every question it holds (the
/// question tool takes up to four), each answerable in the chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatQuestionDto.ts"))]
pub struct ChatQuestionDto {
    /// Names this dialog until it is answered; an answer carries it back.
    pub id: String,
    /// The dialog's questions, in the order the terminal asks them.
    pub questions: Vec<ChatQuestionItemDto>,
}

/// The answer to one question of a dialog: choices, words, or both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatAnswerItemDto.ts"))]
pub struct ChatAnswerItemDto {
    /// The choices picked, each counted from 1 as the dialog numbers them. One
    /// for a pick-one question, any number for a pick-several one.
    #[serde(default)]
    pub options: Vec<u32>,
    /// Words typed as the dialog's own "Other" answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub text: Option<String>,
}

/// An answer to the dialog a terminal waits on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatAnswerDto.ts"))]
pub struct ChatAnswerDto {
    /// The space whose terminal waits: `coordinator`, or a task's id.
    pub space: String,
    /// The dialog's id, as the page gave it.
    pub id: String,
    /// One answer per question, in the dialog's order; every question needs one.
    pub answers: Vec<ChatAnswerItemDto>,
}

/// What one answer did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatAnswerReply.ts"))]
pub struct ChatAnswerReply {
    /// The space whose dialog got the keys.
    pub space: String,
    /// True when the keys were pressed in the agent's pane.
    pub answered: bool,
}

/// One chat line to type into a space's agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatSendDto.ts"))]
pub struct ChatSendDto {
    /// The space to type into: `coordinator`, or a task's id.
    pub space: String,
    /// The words to send, as one turn of the person's input. May be empty when
    /// files are attached.
    pub text: String,
    /// Files to attach, picked by the person on this machine. Each is copied into
    /// the agent's own working directory (`.shprd/attachments/`, kept out of git)
    /// so the agent reads it without a permission prompt, and the message names
    /// the copy by path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub attachments: Option<Vec<ChatAttachmentDto>>,
}

/// One file to attach to a chat line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatAttachmentDto.ts"))]
pub struct ChatAttachmentDto {
    /// The file's absolute path on the machine the service runs on. Only the
    /// local token door may name a path; a session sends `upload` instead.
    #[serde(default)]
    #[cfg_attr(feature = "export-ts", ts(optional = nullable))]
    pub path: String,
    /// The id `POST /api/chat/upload` answered for bytes this caller sent: the
    /// way a web session attaches a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub upload: Option<String>,
    /// The name to give the copy, when not the file's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub name: Option<String>,
}

/// What one send did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatSendReply.ts"))]
pub struct ChatSendReply {
    /// The space the line went to.
    pub space: String,
    /// True when the line was typed into the agent's pane. A refusal is an
    /// error answer instead, so a `true` here means the host took it.
    pub sent: bool,
    /// One plain sentence about something shprd did first so the line could be
    /// sent (it made the folder a git repository), when it did. The chat shows it
    /// once, above the conversation.
    pub notice: Option<String>,
}

/// A request to stop a space's agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatStopDto.ts"))]
pub struct ChatStopDto {
    /// The space to stop: `coordinator`, or a task's id.
    pub space: String,
}

/// What one stop did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "ChatStopReply.ts"))]
pub struct ChatStopReply {
    /// The space whose agent got the Escape.
    pub space: String,
    /// True when the key was pressed in the agent's pane.
    pub stopped: bool,
}

/// What one write did to the key it named.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "SettingsOutcomeDto.ts"))]
pub enum SettingsOutcomeDto {
    /// The value is now in the scope's layer.
    Stored,
    /// The value equals what the scope would inherit, so nothing was stored.
    EqualToInherited,
    /// The key was removed from the scope's layer.
    Removed,
    /// The key was not in the scope's layer, so there was nothing to remove.
    WasUnset,
    /// A value this client does not know, sent by a newer service.
    #[serde(other)]
    Unknown,
}

impl From<shprd_core::settings::Source> for SettingsSourceDto {
    fn from(source: shprd_core::settings::Source) -> Self {
        match source {
            shprd_core::settings::Source::Task => Self::Task,
            shprd_core::settings::Source::RepoEntry => Self::RepoEntry,
            shprd_core::settings::Source::You => Self::You,
            shprd_core::settings::Source::Legacy => Self::Legacy,
            shprd_core::settings::Source::RepoFile => Self::RepoFile,
            shprd_core::settings::Source::BuiltIn => Self::BuiltIn,
        }
    }
}

impl From<shprd_core::settings::WriteOutcome> for SettingsOutcomeDto {
    fn from(outcome: shprd_core::settings::WriteOutcome) -> Self {
        match outcome {
            shprd_core::settings::WriteOutcome::Stored => Self::Stored,
            shprd_core::settings::WriteOutcome::EqualToInherited => Self::EqualToInherited,
            shprd_core::settings::WriteOutcome::Removed => Self::Removed,
            shprd_core::settings::WriteOutcome::WasUnset => Self::WasUnset,
        }
    }
}

impl SettingsDto {
    /// Project resolved settings for the API.
    pub fn from_resolved(
        resolved: &shprd_core::settings::Resolved,
        repo: Option<&str>,
        problems: Vec<String>,
        not_checked: Option<String>,
    ) -> Self {
        Self {
            repo: repo.map(str::to_owned),
            values: resolved
                .rows()
                .into_iter()
                .map(|row| SettingsValueDto {
                    key: row.key,
                    value: row.value.as_ref().map(shprd_core::settings::Value::to_json),
                    source: row.source.map(SettingsSourceDto::from),
                    yours: None,
                })
                .collect(),
            problems,
            not_checked,
        }
    }

    /// Mark each row this repository's entry sets with the person's own value
    /// for the key underneath it (`yours`), read from their defaults layer.
    #[must_use]
    pub fn with_yours(mut self, you: &shprd_core::settings::Layer) -> Self {
        for row in &mut self.values {
            if row.source == Some(SettingsSourceDto::RepoEntry) {
                row.yours = you
                    .get_named(&row.key)
                    .map(shprd_core::settings::Value::to_json);
            }
        }
        self
    }
}

#[cfg(feature = "export-ts")]
/// Every type the API exports, as `(file name, file contents)`.
///
/// Order does not matter: the generator writes one file per type and takes each
/// type's own imports from its declaration.
pub fn exports(cfg: &ts_rs::Config) -> Result<Vec<(String, String)>, ts_rs::ExportError> {
    fn one<T: TS + 'static>(cfg: &ts_rs::Config) -> Result<(String, String), ts_rs::ExportError> {
        let name = match T::output_path().and_then(|path| path.to_str().map(str::to_owned)) {
            Some(name) => name,
            None => format!("{}.ts", T::ident(cfg)),
        };
        Ok((name, T::export_to_string(cfg)?))
    }
    Ok(vec![
        one::<TaskStatusDto>(cfg)?,
        one::<TaskModeDto>(cfg)?,
        one::<DerivedStatusDto>(cfg)?,
        one::<RowActionDto>(cfg)?,
        one::<NeedKindDto>(cfg)?,
        one::<CardKindDto>(cfg)?,
        one::<TaskDerivedDto>(cfg)?,
        one::<ReportStatusDto>(cfg)?,
        one::<SeverityDto>(cfg)?,
        one::<RunDto>(cfg)?,
        one::<RunEndDto>(cfg)?,
        one::<ReleaseFlowDto>(cfg)?,
        one::<ReleaseFlowAnswerDto>(cfg)?,
        one::<LeftTaskDto>(cfg)?,
        one::<FailedStepDto>(cfg)?,
        one::<LastTickDto>(cfg)?,
        one::<TaskDto>(cfg)?,
        one::<TaskPrDto>(cfg)?,
        one::<PrStateDto>(cfg)?,
        one::<NewTaskDto>(cfg)?,
        one::<AgentOpenDto>(cfg)?,
        one::<AgentTabDto>(cfg)?,
        one::<SpaceDto>(cfg)?,
        one::<IntegrationPrDto>(cfg)?,
        one::<IntegrationSummaryDto>(cfg)?,
        one::<LiveAgentDto>(cfg)?,
        one::<LiveSpaceDto>(cfg)?,
        one::<LiveTaskDto>(cfg)?,
        one::<LiveViewDto>(cfg)?,
        one::<LiveRepoDto>(cfg)?,
        one::<LiveAgentsDto>(cfg)?,
        one::<RepoDto>(cfg)?,
        one::<ReposDto>(cfg)?,
        one::<AgentOutputDto>(cfg)?,
        one::<AgentAttachDto>(cfg)?,
        one::<FileChangeDto>(cfg)?,
        one::<CommitDto>(cfg)?,
        one::<TaskChangesDto>(cfg)?,
        one::<TaskProgressDto>(cfg)?,
        one::<CoordinatorAskDto>(cfg)?,
        one::<AttemptDto>(cfg)?,
        one::<ReportDto>(cfg)?,
        one::<CheckDto>(cfg)?,
        one::<GateDto>(cfg)?,
        one::<FindingDto>(cfg)?,
        one::<RemarkAnswerDto>(cfg)?,
        one::<RemarkOfDto>(cfg)?,
        one::<DecisionDto>(cfg)?,
        one::<DecisionsDto>(cfg)?,
        one::<AnswerRemarkRequest>(cfg)?,
        one::<ReviewDto>(cfg)?,
        one::<AgentDto>(cfg)?,
        one::<NeedDto>(cfg)?,
        one::<NeedsYouDto>(cfg)?,
        one::<NeedsYouItemDto>(cfg)?,
        one::<NeedsYouKindDto>(cfg)?,
        one::<AskKindDto>(cfg)?,
        one::<AskDto>(cfg)?,
        one::<AskListDto>(cfg)?,
        one::<AnswerAsk>(cfg)?,
        one::<AskReply>(cfg)?,
        one::<ChatMessageDto>(cfg)?,
        one::<ChatToolDto>(cfg)?,
        one::<ChatDto>(cfg)?,
        one::<ChatSendDto>(cfg)?,
        one::<ChatAttachmentDto>(cfg)?,
        one::<ChatSendReply>(cfg)?,
        one::<ChatOptionDto>(cfg)?,
        one::<ChatQuestionDto>(cfg)?,
        one::<ChatQuestionItemDto>(cfg)?,
        one::<ChatAnswerItemDto>(cfg)?,
        one::<ChatAnswerDto>(cfg)?,
        one::<ChatAnswerReply>(cfg)?,
        one::<ChatStopDto>(cfg)?,
        one::<ChatStopReply>(cfg)?,
        one::<TerminalServerMsg>(cfg)?,
        one::<TerminalClientMsg>(cfg)?,
        one::<SnapshotDto>(cfg)?,
        one::<HealthDto>(cfg)?,
        one::<EventNoticeDto>(cfg)?,
        one::<ChangeDto>(cfg)?,
        one::<Action>(cfg)?,
        one::<ActionReply>(cfg)?,
        one::<ErrorCode>(cfg)?,
        one::<shprd_remote::dto::LoginRequest>(cfg)?,
        one::<shprd_remote::dto::LoginReply>(cfg)?,
        one::<shprd_remote::dto::LoginFailure>(cfg)?,
        one::<shprd_remote::dto::LogoutReply>(cfg)?,
        one::<shprd_remote::dto::ViaDto>(cfg)?,
        one::<shprd_remote::dto::SessionInfoDto>(cfg)?,
        one::<shprd_remote::dto::SessionDto>(cfg)?,
        one::<shprd_remote::dto::SessionListDto>(cfg)?,
        one::<shprd_remote::UaClass>(cfg)?,
        one::<shprd_remote::dto::TunnelStartRequest>(cfg)?,
        one::<shprd_remote::dto::TunnelProviderDto>(cfg)?,
        one::<shprd_remote::dto::TunnelStatusDto>(cfg)?,
        one::<ErrorBody>(cfg)?,
        one::<WsMessage>(cfg)?,
        one::<ClientMessage>(cfg)?,
        one::<SettingsSourceDto>(cfg)?,
        one::<SettingsValueDto>(cfg)?,
        one::<SettingsDto>(cfg)?,
        one::<SettingsPutDto>(cfg)?,
        one::<UpdatesDto>(cfg)?,
        one::<SettingsAlsoDto>(cfg)?,
        one::<SettingsWriteDto>(cfg)?,
        one::<PromptDto>(cfg)?,
        one::<PromptStateDto>(cfg)?,
        one::<PromptPutDto>(cfg)?,
        one::<PromptSummaryDto>(cfg)?,
        one::<PromptListDto>(cfg)?,
        one::<SettingsOutcomeDto>(cfg)?,
        one::<RosterDto>(cfg)?,
        one::<ProgramDto>(cfg)?,
        one::<ModelChoiceDto>(cfg)?,
        one::<PermissionDto>(cfg)?,
        one::<ModelsSourceDto>(cfg)?,
        one::<GraphDto>(cfg)?,
        one::<DagrDto>(cfg)?,
        one::<DagrOriginDto>(cfg)?,
    ])
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn every_client_read_enum_survives_a_value_from_a_newer_service() {
        let newer = "\"from_a_newer_build\"";
        assert_eq!(
            serde_json::from_str::<RowActionDto>(newer).unwrap(),
            RowActionDto::Unknown
        );
        assert_eq!(
            serde_json::from_str::<PrStateDto>(newer).unwrap(),
            PrStateDto::Unknown
        );
        assert_eq!(
            serde_json::from_str::<ReportStatusDto>(newer).unwrap(),
            ReportStatusDto::Unknown
        );
        assert_eq!(
            serde_json::from_str::<SeverityDto>(newer).unwrap(),
            SeverityDto::Unknown
        );
        assert_eq!(
            serde_json::from_str::<RemarkAnswerDto>(newer).unwrap(),
            RemarkAnswerDto::Unknown
        );
        assert_eq!(
            serde_json::from_str::<SettingsSourceDto>(newer).unwrap(),
            SettingsSourceDto::Unknown
        );
        assert_eq!(
            serde_json::from_str::<PromptStateDto>(newer).unwrap(),
            PromptStateDto::Unknown
        );
        assert_eq!(
            serde_json::from_str::<ModelsSourceDto>(newer).unwrap(),
            ModelsSourceDto::Unknown
        );
        assert_eq!(
            serde_json::from_str::<SettingsOutcomeDto>(newer).unwrap(),
            SettingsOutcomeDto::Unknown
        );
    }

    #[test]
    fn an_enum_value_from_a_newer_service_reads_as_unknown() {
        let status: TaskStatusDto = serde_json::from_str("\"paused\"").unwrap();
        assert_eq!(status, TaskStatusDto::Unknown);
        let derived: DerivedStatusDto = serde_json::from_str("\"parked\"").unwrap();
        assert_eq!(derived, DerivedStatusDto::Unknown);
        let need: NeedKindDto = serde_json::from_str("\"billing\"").unwrap();
        assert_eq!(need, NeedKindDto::Unknown);
        let ask: AskKindDto = serde_json::from_str("\"survey\"").unwrap();
        assert_eq!(ask, AskKindDto::Unknown);
        let card: CardKindDto = serde_json::from_str("\"warning\"").unwrap();
        assert_eq!(card, CardKindDto::Unknown);
        let known: TaskStatusDto = serde_json::from_str("\"working\"").unwrap();
        assert_eq!(known, TaskStatusDto::Working);
    }

    fn task_add() -> Action {
        Action::TaskAdd {
            task: Some("T1".to_string()),
            title: "t".to_string(),
            scope: vec!["crates/a".to_string()],
            acceptance: vec!["works".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
            start: false,
            mode: TaskModeDto::Code,
        }
    }

    #[test]
    fn both_spellings_of_a_kind_are_the_same_action() {
        let dotted = serde_json::json!({
            "kind": "task.add", "task": "T1", "title": "t",
            "scope": ["crates/a"], "acceptance": ["works"],
        });
        let snake = serde_json::json!({
            "kind": "task_add", "task": "T1", "title": "t",
            "scope": ["crates/a"], "acceptance": ["works"],
        });
        assert_eq!(Action::from_value(dotted).expect("dotted"), task_add());
        assert_eq!(Action::from_value(snake).expect("snake"), task_add());
        assert_eq!(task_add().kind(), "task.add");
    }

    #[test]
    fn every_action_kind_is_listed() {
        for action in [
            task_add(),
            Action::TaskStatus {
                task: "T1".to_string(),
                msg: "halfway".to_string(),
                progress: Some(50),
            },
            Action::TaskStart {
                task: "T1".to_string(),
            },
            Action::TaskRetry {
                task: "T1".to_string(),
            },
            Action::TaskStop {
                task: "T1".to_string(),
            },
            Action::TaskDrop {
                task: "T1".to_string(),
                reason: "not needed".to_string(),
            },
            Action::TaskAccept {
                task: "T1".to_string(),
            },
            Action::TaskResendBrief {
                task: "T1".to_string(),
            },
            Action::TaskReviewAgain {
                task: "T1".to_string(),
            },
        ] {
            assert!(
                Action::KINDS.contains(&action.kind()),
                "{} is a kind nobody lists",
                action.kind()
            );
            // And the snake spelling of it round-trips too.
            let snake = action.kind().replace('.', "_");
            assert!(Action::KINDS.contains(&snake.as_str()), "{snake}");
        }
    }

    #[test]
    fn the_persons_task_verbs_parse() {
        let drop = Action::from_value(serde_json::json!({
            "kind": "task_drop", "task": "T1", "reason": "not needed",
        }))
        .expect("a drop");
        assert_eq!(
            drop,
            Action::TaskDrop {
                task: "T1".to_string(),
                reason: "not needed".to_string(),
            }
        );
        assert_eq!(drop.kind(), "task.drop");
        let many = Action::from_value(serde_json::json!({
            "kind": "task_drop_many", "tasks": ["T1", "T2"], "reason": "old",
        }))
        .expect("a bulk drop");
        assert_eq!(many.kind(), "task.drop_many");
        assert!(
            many.is_destructive(),
            "a bulk drop is as destructive as a drop"
        );
        let accept = Action::from_value(serde_json::json!({
            "kind": "task.accept", "task": "T1",
        }))
        .expect("an accept");
        assert_eq!(accept.kind(), "task.accept");
        let start = Action::from_value(serde_json::json!({
            "kind": "task.start", "task": "T1",
        }))
        .expect("a start");
        assert_eq!(start.kind(), "task.start");
        let resend = Action::from_value(serde_json::json!({
            "kind": "task_resend_brief", "task": "T1",
        }))
        .expect("a resend");
        assert_eq!(resend.kind(), "task.resend_brief");
    }

    #[test]
    fn adding_a_task_and_syncing_the_run_are_destructive_but_a_status_is_not() {
        let add = Action::from_value(serde_json::json!({"kind": "task.add", "title": "t"}))
            .expect("an add");
        assert!(add.is_destructive(), "the pass starts an added task");
        let sync = Action::from_value(serde_json::json!({"kind": "run.sync"})).expect("a sync");
        assert!(sync.is_destructive());
        let status = Action::from_value(serde_json::json!({
            "kind": "task.status", "task": "T1", "msg": "x",
        }))
        .expect("a status");
        assert!(!status.is_destructive());
    }

    #[test]
    fn a_task_status_parses_with_and_without_progress() {
        let with = Action::from_value(serde_json::json!({
            "kind": "task_status", "task": "T1", "msg": "halfway", "progress": 50,
        }))
        .expect("a status with progress");
        assert_eq!(
            with,
            Action::TaskStatus {
                task: "T1".to_string(),
                msg: "halfway".to_string(),
                progress: Some(50),
            }
        );
        let without = Action::from_value(serde_json::json!({
            "kind": "task.status", "task": "T1", "msg": "halfway",
        }))
        .expect("a status without progress");
        assert_eq!(
            without,
            Action::TaskStatus {
                task: "T1".to_string(),
                msg: "halfway".to_string(),
                progress: None,
            }
        );
    }

    #[test]
    fn an_empty_scope_and_acceptance_default_to_nothing() {
        let action = Action::from_value(serde_json::json!({
            "kind": "task.add", "task": "T1", "title": "t",
        }))
        .expect("the optional lists default");
        match action {
            Action::TaskAdd {
                scope, acceptance, ..
            } => {
                assert!(scope.is_empty());
                assert!(acceptance.is_empty());
            }
            other => panic!("expected a task.add, got {other:?}"),
        }
    }

    #[test]
    fn an_answer_request_names_a_known_remark_kind_only() {
        let ok: AnswerRemarkRequest =
            serde_json::from_str(r#"{"attempt":1,"of":"decision","index":2,"answer":"fix_it"}"#)
                .unwrap();
        assert_eq!(ok.remark(), shprd_core::review::RemarkRef::Decision(2));
        assert!(
            serde_json::from_str::<AnswerRemarkRequest>(
                r#"{"attempt":1,"of":"banana","index":2,"answer":"fix_it"}"#
            )
            .is_err()
        );
    }
}

/// What a graph block needs to draw the run, from `GET /api/graph`.
///
/// The block itself is a terminal running dagr (`dagr view <run_json>`), so this
/// answer carries the command to run and where the program came from, not the
/// document: dagr reads the file and follows it. `message` is set only when
/// there is no program, and it names the setting a person has to fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "GraphDto.ts"))]
pub struct GraphDto {
    /// The repository the service serves.
    pub repo: String,
    /// Where the projection lives: `<repo>/.dagr/run.json`.
    pub run_json: String,
    /// The run's identity, or `null` before `shprd run start`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub run: Option<String>,
    /// The program that draws it, or `null` when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub dagr: Option<DagrDto>,
    /// The command the block runs, `[dagr, view, run_json]`; empty without a
    /// program.
    pub argv: Vec<String>,
    /// The settings key that names the program, so a message can say which key
    /// to change instead of "configure it somewhere".
    pub setting: String,
    /// Why there is no program, in one line, when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub message: Option<String>,
}

/// What the Updates page shows: the installed version, whether a newer release
/// exists, and how the last check went.
///
/// A check that failed says so (`check_ok` false with `error`); it is never
/// shown as "up to date". `auto` is the `updates.auto` setting, which only the
/// desktop may change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "UpdatesDto.ts"))]
pub struct UpdatesDto {
    /// The version this service runs.
    pub installed: String,
    /// The newest release the last check found, when it found one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub latest: Option<String>,
    /// Whether `latest` is newer than `installed`.
    pub available: bool,
    /// Where that release's notes are (its page on GitHub), when one is newer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub notes_url: Option<String>,
    /// When the last check ended, ms since the Unix epoch; absent before the
    /// first one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub checked_at_ms: Option<u64>,
    /// Whether the last check reached GitHub; absent before the first one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub check_ok: Option<bool>,
    /// Why the last check failed, in one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub error: Option<String>,
    /// Whether `updates.auto` is on.
    pub auto: bool,
    /// One line about the update that the page and the status row show: the
    /// hint when auto-update is off, or why shprd did not upgrade by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-ts", ts(optional))]
    pub note: Option<String>,
}

/// The program that draws the graph, and the probe that found it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[cfg_attr(feature = "export-ts", ts(export_to = "DagrDto.ts"))]
pub struct DagrDto {
    /// The executable to run.
    pub path: String,
    /// Which probe named it: the setting, `PATH` or the herdr plugin folder.
    pub origin: DagrOriginDto,
}

/// Where the graph program was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-ts", ts(export_to = "DagrOriginDto.ts"))]
pub enum DagrOriginDto {
    /// `$SHPRD_DAGR_BIN`.
    Env,
    /// The `graph.dagr` setting.
    Setting,
    /// A `dagr` on `PATH`.
    Path,
    /// The `herdr-dagr` herdr plugin's checkout.
    Plugin,
}
