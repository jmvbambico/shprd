//! The tick: one pure pass that moves every task forward as far as it may.
//!
//! Shepherdr runs one pass every fifteen seconds and moves every task as far as
//! it legally can. This module is that pass for shprd, and it is a pure function
//! of what it is given: the folded run, the derived status of every task (the
//! eight words `shprd-views` derives), the config and a snapshot of the facts
//! that live outside the log — what the forge says about a task's pull request
//! and which tasks have an agent running right now. Nothing here touches a file,
//! a network or a clock, so the whole pass is tested with fixtures.
//!
//! The actions are deliberately few:
//!
//! - [`Step::Start`] a queued task whose `deps` have all landed, up to the
//!   configured concurrency cap ([`crate::config::Tick::max_running`]);
//! - [`Step::Review`] a task that handed in work which passed its own checks,
//!   when it has no review request for that attempt: the engine starts the
//!   reviewer, not the worker (see `docs/decisions.md`, 2026-11-14);
//! - [`Step::Verdict`] a task whose reviewer has written its findings and not
//!   decided them: the file is the reviewer's whole output, so the engine is
//!   what turns it into a gate result;
//! - [`Step::Land`] a task `shprd_core::rules::ready_to_land` accepts, when its
//!   merge policy allows it;
//! - [`Step::MarkLanded`] a task whose pull request merged outside shprd;
//! - [`Step::SendBack`] a task whose review failed while review rounds are
//!   left: a new attempt, through the same spawn path a person's
//!   `agent spawn --task` uses, which already carries the reviewer's findings
//!   into the new brief;
//! - [`Step::Escalate`] a task whose review stalled (the same finding came back,
//!   or its rounds are spent): one card for the coordinator to settle, recorded
//!   even when the run has no coordinator;
//! - [`Step::NeedsYou`] for a task whose policy is `ask`, recorded once and not
//!   again on every pass.
//!
//! Hand-in and agent nudges are not the tick's business.
//!
//! Two properties hold and are tested: the same input always yields the same
//! actions, and a state that already recorded an action's effect yields none of
//! it again.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::config::{Config, MergePolicy};
use crate::event::{LandOutcome, ReportStatus, TaskId};
use crate::gate::{self, Next};
use crate::rules;
use crate::state::{RunState, Task, TaskStatus};

/// The eight words a task's row shows, as the planner reads them.
///
/// It mirrors `shprd_views::derived::DerivedStatus`. It is a separate type
/// because `shprd-core` sits below `shprd-views`, so the projector cannot be a
/// dependency here; the service, which depends on both, maps one onto the other
/// and hands the planner this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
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
    /// Its agent is at rest and said ready.
    Ready,
    /// Its merge is under way.
    Merging,
    /// Finished, or it never will be.
    Done,
}

impl Phase {
    /// The phase of a folded status, when the caller has no derived row.
    ///
    /// The fold knows less than the derived status — it cannot see a live
    /// terminal — so this is only the fallback for a caller that passes no
    /// derived row at all.
    pub fn of(status: TaskStatus) -> Self {
        match status {
            TaskStatus::Queued => Self::ToDo,
            TaskStatus::Working => Self::Working,
            TaskStatus::Reported | TaskStatus::Passed => Self::Ready,
            TaskStatus::Failed => Self::NeedsYou,
            TaskStatus::Integrated | TaskStatus::Dropped => Self::Done,
        }
    }
}

/// What the forge says about one task's pull request.
///
/// Every field is the forge's word: `checks` is `None` while they run or when
/// the forge cannot say, which the planner reads as "not known to pass".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrFacts {
    /// Whether the pull request is open.
    pub open: bool,
    /// Whether the forge has merged it.
    pub merged: bool,
    /// Whether its checks passed, when the forge reports a verdict.
    pub checks: Option<bool>,
    /// The commit the pull request's head branch is at.
    pub head: Option<String>,
    /// The forge's number for it, when known.
    pub number: Option<u64>,
    /// Since when (ms since the epoch) `checks` has had no verdict at this
    /// head: running, cancelled with no other run, or not there at all.
    ///
    /// The service keeps the first time it saw this state, because the forge
    /// cache's own times are refreshed on every read. `None` when a verdict is
    /// known, or the service has not seen the state yet.
    #[serde(default)]
    pub checks_since_ms: Option<u64>,
    /// The forge reported no checks at all for the pull request.
    #[serde(default)]
    pub checks_none_reported: bool,
    /// The checks that have not finished, by name.
    #[serde(default)]
    pub checks_unfinished: Vec<String>,
    /// The checks whose only runs were cancelled (a job no runner picked up):
    /// the engine reruns these itself before any card.
    #[serde(default)]
    pub checks_cancelled: Vec<String>,
    /// How many times the engine has already rerun cancelled checks at this
    /// commit.
    #[serde(default)]
    pub checks_reruns: u32,
    /// The forge says the pull request conflicts with its base. It never
    /// merges as it is, and the forge runs no checks for it, so the land step
    /// treats it as a clash (send back) rather than a wait for checks.
    #[serde(default)]
    pub conflicting: bool,
}

/// The facts a pass needs that the log does not hold.
///
/// A fact that could not be fetched (the forge is down, a repository has no
/// remote) is simply absent: [`Facts::prs`] has no entry for that task and
/// [`Facts::live`] names no agent. The planner then takes no action that
/// depends on it, which is the difference between "not merged" and "not known".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facts {
    /// What the forge says, by task id.
    pub prs: BTreeMap<String, PrFacts>,
    /// The tasks that have an agent running now.
    pub live: BTreeSet<String>,
    /// True when the host could not be asked this pass, so [`Facts::live`] is
    /// unknown rather than empty.
    ///
    /// A step that reads liveness (a start, a send-back, the card for a moved
    /// branch whose worker has exited) is not planned; every other step is.
    #[serde(default)]
    pub live_unknown: bool,
    /// True when the repository has no remote or no forge, so a landing goes to
    /// the run's integration branch locally rather than through a pull request.
    ///
    /// The `checks` policy then reads the hand-in's own checks report, because a
    /// repository with no forge has no CI to ask.
    #[serde(default)]
    pub local: bool,
    /// The tasks whose reviewer's findings file has settled.
    ///
    /// A reviewer writes `findings.json` and stops; a file that is younger than
    /// [`crate::review::FINDINGS_SETTLE`] may still be being written, so it is not
    /// in this set and the pass decides nothing from it. The planner reads only
    /// this fact: reading and judging the file is the executor's work.
    #[serde(default)]
    pub settled_findings: BTreeSet<String>,
    /// The tasks whose settled findings file was modified after the engine
    /// escalated an earlier, unreadable one.
    ///
    /// A reviewer that rewrites its file after the card is raised has fixed its
    /// own mistake, so the file is read again and the card retires when the
    /// verdict lands. Only meaningful alongside `settled_findings`.
    #[serde(default)]
    pub rewritten_findings: BTreeSet<String>,
    /// The tasks whose real diff touches a protected path, declared in scope or
    /// not (`shprd_git::changed::protected_hold_for_task`).
    ///
    /// Such a task never lands by itself: under an automatic merge policy it
    /// waits for the person's Accept, as under `ask`. Nothing is refused.
    #[serde(default)]
    pub protected: BTreeSet<String>,
    /// The tasks whose branch tip is not the commit their hand-in named: the
    /// worker committed again after reporting.
    ///
    /// Only a task the planner could land is looked at. A worker pane that is
    /// merely busy (a background shell left running) is not in this set, so it
    /// does not hold a landing; one that wrote more is.
    #[serde(default)]
    pub moved: BTreeSet<String>,
    /// The branch tip of each task that could land, as this pass read it.
    ///
    /// The tip is what a landing pushes and merges, so it is the commit an
    /// approval has to name and a review has to have seen
    /// ([`rules::may_land`]). A task whose tip could not be read has no entry
    /// (and is in [`Facts::moved`]), and is never taken as approved.
    #[serde(default)]
    pub tips: BTreeMap<String, String>,
    /// The time this pass read the forge, ms since the epoch: what a "since
    /// when" in [`PrFacts`] is measured against, so the planner reads no clock.
    #[serde(default)]
    pub now_ms: u64,
}

impl Facts {
    /// The branch tip this pass read for `task`, if it read one.
    pub fn tip(&self, task: &str) -> Option<&str> {
        self.tips.get(task).map(String::as_str)
    }

    /// Whether `task` must not land at its branch tip as this pass read it: the
    /// tip is past the commit its review saw ([`rules::moved_after_review`]),
    /// or it could not be read ([`Facts::moved`]).
    ///
    /// The planner and the board both ask this, so a task the land step would
    /// refuse is held by both, whatever head its pull request shows.
    pub fn held_at_tip(&self, task: &Task) -> bool {
        self.moved.contains(&task.id)
            || self
                .tip(&task.id)
                .is_some_and(|tip| rules::moved_after_review(task, tip))
    }

    /// The pull request facts for `task`, if the forge could be asked.
    pub fn pr(&self, task: &str) -> Option<&PrFacts> {
        self.prs.get(task)
    }

    /// Whether `task` has an agent running right now.
    pub fn is_live(&self, task: &str) -> bool {
        self.live.contains(task)
    }
}

/// One thing a pass decided to do, and to which task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Step {
    /// Put a worker on a queued task whose dependencies have all landed.
    Start {
        /// The task to start.
        task: String,
    },
    /// Start the engine's reviewer on a task that just handed in.
    Review {
        /// The task to review.
        task: String,
    },
    /// Pass a task that handed in clean checks while review is off.
    ///
    /// Review is off for the repository (`tasks.review_rounds = 0`, or no
    /// reviewer), so the hand-in's own checks are the only verdict there is.
    /// The executor records it as a `ReviewSkipped` event.
    SkipReview {
        /// The task to pass.
        task: String,
    },
    /// Decide the review of a task whose reviewer has written its findings.
    Verdict {
        /// The task whose review is decided.
        task: String,
    },
    /// Land a task through its own pull request.
    Land {
        /// The task to land.
        task: String,
        /// The policy the landing runs under.
        policy: MergePolicy,
    },
    /// Record that a task's pull request was merged outside shprd.
    MarkLanded {
        /// The task whose work is in.
        task: String,
        /// What the forge reported.
        outcome: LandOutcome,
        /// The commit that landed, when the forge named it.
        head: Option<String>,
        /// The pull request that carried it, when known.
        number: Option<u64>,
    },
    /// Tell a human that a ready task waits on them.
    NeedsYou {
        /// The task that needs them.
        task: String,
        /// What needs deciding, in one line.
        body: String,
    },
    /// Ask a person about a queued task whose dependency was dropped.
    ///
    /// A dropped dependency never lands, so the dependent would wait for ever.
    /// The executor raises one card per dependent and dependency, with the
    /// choices `start anyway` and `drop it`.
    DepDropped {
        /// The dependent task.
        task: String,
        /// The dropped dependency.
        dep: String,
        /// What the card says.
        body: String,
    },
    /// Close a stuck-checks card that says "no checks" once checks exist.
    ChecksStuckClose {
        /// The task whose card is stale.
        task: String,
        /// The id of the card to close.
        ask: String,
    },
    /// Ask a person about a pull request whose checks never settle.
    ///
    /// Raised once checks have been unfinished for [`gate::CHECKS_WAIT_MS`], or
    /// none were reported for [`gate::NO_CHECKS_GRACE_MS`], under the `checks`
    /// policy: the land step would otherwise wait with no end and no card.
    ChecksStuck {
        /// The task whose pull request waits.
        task: String,
        /// The id of the ask that carries the choices.
        ask: String,
        /// What the card says, naming the checks.
        body: String,
    },
    /// Rerun the checks of a pull request that were cancelled with no other run
    /// (no runner picked the job up), instead of raising a card.
    ///
    /// Bounded by [`gate::MAX_CHECKS_RERUNS`] per commit; a card follows only
    /// once the reruns are spent and the checks still do not settle.
    RerunChecks {
        /// The task whose pull request has the cancelled checks.
        task: String,
        /// The pull request's number.
        number: u64,
        /// The commit the checks belong to.
        head: String,
        /// The cancelled checks, by name.
        checks: Vec<String>,
        /// Which rerun this is (1-based).
        attempt: u32,
    },
    /// Send a task whose review failed back for another attempt.
    ///
    /// The attempt is started by the same spawn path a person's
    /// `shprd agent spawn --task` runs, so the new brief carries "why the
    /// previous attempt was sent back" from the failed review gate the log
    /// holds, and nothing about spawning is written twice.
    SendBack {
        /// The task to try again.
        task: String,
        /// The attempt that failed its review and that this replaces.
        attempt: u32,
    },
    /// Raise the card of a task whose review stalled, for the coordinator to
    /// settle: the same finding came back, or the review rounds are spent.
    ///
    /// It is planned for a failed review whose card is not raised yet, so it
    /// appears under the service's tick alone, with no coordinator and no
    /// orchestrator to tell. The executor records exactly one card per failure,
    /// and its choices once, as an ask a board answers through the API.
    Escalate {
        /// The task that needs them.
        task: String,
        /// What failed, and the person's choices, in one line.
        body: String,
        /// The id of the ask that carries the choices.
        ask: String,
        /// The action taken if nobody answers.
        default_action: String,
    },
}

impl Step {
    /// The task this step is about.
    pub fn task(&self) -> &str {
        match self {
            Self::Start { task }
            | Self::Review { task }
            | Self::SkipReview { task }
            | Self::Verdict { task }
            | Self::Land { task, .. }
            | Self::MarkLanded { task, .. }
            | Self::NeedsYou { task, .. }
            | Self::DepDropped { task, .. }
            | Self::ChecksStuck { task, .. }
            | Self::ChecksStuckClose { task, .. }
            | Self::RerunChecks { task, .. }
            | Self::SendBack { task, .. }
            | Self::Escalate { task, .. } => task,
        }
    }

    /// The step's name, as a result line spells it.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Start { .. } => "start",
            Self::Review { .. } => "review",
            Self::SkipReview { .. } => "skip_review",
            Self::Verdict { .. } => "verdict",
            Self::Land { .. } => "land",
            Self::MarkLanded { .. } => "mark_landed",
            Self::NeedsYou { .. } => "needs_you",
            Self::DepDropped { .. } => "dep_dropped",
            Self::ChecksStuck { .. } => "checks_stuck",
            Self::ChecksStuckClose { .. } => "checks_stuck_close",
            Self::RerunChecks { .. } => "rerun_checks",
            Self::SendBack { .. } => "send_back",
            Self::Escalate { .. } => "escalate",
        }
    }
}

/// Everything one pass is planned from.
#[derive(Debug)]
pub struct Input<'a> {
    /// The folded run.
    pub state: &'a RunState,
    /// Every task's derived status, by id.
    pub phases: &'a BTreeMap<String, Phase>,
    /// The facts the log does not hold.
    pub facts: &'a Facts,
    /// The resolved config: the merge policy and the tick's own settings.
    pub config: &'a Config,
    /// Whether the engine reviews a task when it hands in.
    ///
    /// It comes from the settings: a reviewer role that may review and names a
    /// program to run it. With no reviewer configured there is nothing to
    /// start, so a pass plans no [`Step::Review`].
    pub review: bool,
}

/// Plans one pass: every action to take now, in [`start_order`].
///
/// A finished run, or one that never started, gets nothing: there is nothing to
/// advance. Otherwise each task is asked, in id order, for the one thing that
/// moves it — so the answer never depends on the order the map happens to be
/// visited in.
pub fn plan(input: &Input<'_>) -> Vec<Step> {
    let state = input.state;
    if state.finished {
        return Vec::new();
    }
    if state.run.is_none() {
        return Vec::new();
    }
    // The branch a landing actually writes: a repository with no forge lands
    // inside the run's integration worktree, so that is the branch the policy
    // and the protected list are asked about. Asking about the base branch
    // instead would judge every local landing by `main` and turn `auto` into
    // `ask` for a branch nobody protects.
    let max_running = input.config.tick.max_running.max(1);
    let mut running = running_count(state, input.facts, input.phases);
    let mut steps = Vec::new();
    for task in start_order(state) {
        let id = &task.id;
        let phase = input
            .phases
            .get(id)
            .copied()
            .unwrap_or_else(|| Phase::of(task.status));
        if let Some(step) = step_for(input, task, phase, &mut running, max_running) {
            steps.push(step);
        }
    }
    if state.paused {
        steps.retain(|step| !held_while_paused(step));
    }
    steps
}

/// Whether a paused run holds `step` back.
///
/// A pause stops what puts new work in motion: a worker put on a task, a task's
/// next attempt after a failed review, and a landing. A review in flight may
/// finish, its verdict is decided, and the cards a person reads still appear.
fn held_while_paused(step: &Step) -> bool {
    matches!(
        step,
        Step::Start { .. } | Step::SendBack { .. } | Step::Land { .. }
    )
}

/// The tasks in the order a pass asks them, which is the order slots go out.
///
/// A retry of a task already in progress comes first, then the task the most
/// others wait on (transitively, counting only dependents that have not
/// finished), then the oldest queued, then the numeric id, so `SHP-3` comes
/// before `SHP-30` instead of after `SHP-29`.
fn start_order(state: &RunState) -> Vec<&Task> {
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for task in state.tasks.values() {
        for dep in &task.deps {
            dependents.entry(dep).or_default().push(&task.id);
        }
    }
    let open = |id: &str| {
        state
            .tasks
            .get(id)
            .is_some_and(|t| !matches!(t.status, TaskStatus::Integrated | TaskStatus::Dropped))
    };
    let count = |root: &str| -> usize {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            for next in dependents.get(id).into_iter().flatten() {
                if open(next) && seen.insert(next) {
                    stack.push(next);
                }
            }
        }
        seen.remove(root);
        seen.len()
    };
    let mut keyed: Vec<_> = state
        .tasks
        .values()
        .map(|task| {
            let key = (
                std::cmp::Reverse(!task.attempts.is_empty()),
                std::cmp::Reverse(count(&task.id)),
                task.added_at_ms,
                id_key(&task.id),
            );
            (key, task)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    keyed.into_iter().map(|(_, task)| &**task).collect()
}

/// A task id as a sort key: the prefix, then the number as a number, then the
/// whole id for ids that do not end in one.
fn id_key(id: &str) -> (String, u64, String) {
    match id.rsplit_once('-') {
        Some((prefix, n)) => match n.parse::<u64>() {
            Ok(n) => (prefix.to_string(), n, id.to_string()),
            Err(_) => (id.to_string(), 0, id.to_string()),
        },
        None => (id.to_string(), 0, id.to_string()),
    }
}

/// The one thing that moves `task` forward now, if there is one.
///
/// The order matters: a merge the forge already made outranks landing it again,
/// landing outranks starting anything, and a task is only ever started when
/// nothing else it could do is left.
fn step_for(
    input: &Input<'_>,
    task: &Task,
    phase: Phase,
    running: &mut u32,
    max_running: u32,
) -> Option<Step> {
    let state = input.state;
    let facts = input.facts;
    let pr = facts.pr(&task.id);
    // Its work is already in, whoever merged it: record the fact. The log is
    // what every other rule reads, so a task left at `Passed` would keep
    // blocking its dependents for ever.
    if !matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped)
        && pr.is_some_and(|pr| pr.merged)
    {
        let pr = pr?;
        return Some(Step::MarkLanded {
            task: task.id.clone(),
            outcome: LandOutcome::AlreadyMerged,
            head: pr.head.clone(),
            number: pr
                .number
                .or_else(|| task.pr.as_ref().map(|known| known.number)),
        });
    }
    // The worker hands in; the engine reviews (decisions.md, 2026-11-14). A
    // hand-in that passed its own checks and has no request yet gets one, and
    // that recorded request is what stops the next pass asking again.
    // A review start opens a reviewer tab on the host: with the host unknown it
    // is held (not planned, and not passed as if review were off), and the
    // first pass the host answers plans it.
    if input.review && awaiting_review(task) {
        if facts.live_unknown {
            return None;
        }
        return Some(Step::Review {
            task: task.id.clone(),
        });
    }
    // Review is off: the hand-in's own checks pass it, on the log. Only when
    // review is off by configuration; a review that is on and failed to start
    // never reaches here.
    if !input.review && awaiting_review(task) {
        // A run that has reviews on record and now finds review off is more
        // likely a stray engine reading other settings than a decision: it holds
        // the task and says so on a card, once, instead of passing it silently.
        if run_reviewed(state) {
            let marker = review_off_prefix(&task.id);
            if state.escalations.iter().any(|escalation| {
                escalation.task.as_deref() == Some(task.id.as_str())
                    && escalation.body.starts_with(&marker)
            }) {
                return None;
            }
            return Some(Step::NeedsYou {
                task: task.id.clone(),
                body: format!(
                    "{marker}review is off in the settings this engine reads \
                     (tasks.review_rounds = 0, or no reviewer), though this run reviewed \
                     earlier hand-ins. Check which engine is driving the run; the task waits \
                     for a review."
                ),
            });
        }
        return Some(Step::SkipReview {
            task: task.id.clone(),
        });
    }
    // A reviewer only describes what it found: the file it writes is turned into
    // a gate result by the engine, and a settled file nobody decided yet is that
    // work. The recorded gate is what stops the next pass deciding it again, and
    // a file already escalated as unreadable is a person's to look at.
    if awaiting_verdict(task).is_some()
        && facts.settled_findings.contains(&task.id)
        && (!invalid_findings_escalated(state, task) || facts.rewritten_findings.contains(&task.id))
    {
        return Some(Step::Verdict {
            task: task.id.clone(),
        });
    }
    // A landing already looked at this attempt and found nothing of its own to
    // merge, so there is nothing left to do: the branch has no work beyond its
    // base, and landing it again would record the same fact every pass without
    // moving the task. The fold clears this when a new attempt starts, so only
    // that attempt is held back.
    let nothing_to_merge = task.nothing_to_merge.is_some();
    // The tip is past the commit the review saw (or unreadable): the land step
    // would refuse it, so it is never planned.
    let held = facts.held_at_tip(task);
    // Not while its agent has taken the work up again: a landing judges the
    // commit the branch is at, and an agent that is writing produces another.
    // A task that passed review at the commit it handed in is finished: a pane
    // that still shows busy (background shells, a monitor) has nothing left to do
    // and must not hold the land. Only a worker that took the work up again — a
    // new commit (`moved`) or a new report, which leaves `Passed` — does.
    let finished = (task.status == TaskStatus::Passed || rules::accepted_after_failure(task))
        && !held
        && rules::ready_to_land(task).is_ok();
    let busy = matches!(phase, Phase::Merging)
        || held
        || (!finished && (facts.is_live(&task.id) || matches!(phase, Phase::Working)));
    // A task already landed is never landed again, whatever its approvals or
    // overrides: `ready_to_land` accepts an accepted failure at any status.
    let landed = matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped);
    // A task that could land but whose branch tip is not the commit it was
    // reviewed at never lands by itself and its worker has exited: say so once,
    // so it does not sit on the board with nobody told. A task a person accepted
    // after a failed gate is held the same way: the acceptance was of the commit
    // the review saw, not of what was written after it.
    if !landed
        && held
        && !facts.live_unknown
        && !facts.is_live(&task.id)
        && rules::ready_to_land(task).is_ok()
    {
        if already_told_moved(state, task) {
            return None;
        }
        return Some(Step::NeedsYou {
            task: task.id.clone(),
            body: if facts.tip(&task.id).is_none() {
                // A tip nobody could read is not "new commits": the card the
                // person gets must not offer a review of a commit that is not
                // there.
                needs_you_body_unreadable(&task.id)
            } else if review_unpinned(task) {
                needs_you_body_unpinned(&task.id)
            } else {
                needs_you_body_moved(&task.id)
            },
        });
    }
    // An accepted task waits its turn: only the head of the landing queue is
    // landed, so a pass never starts a second landing while one is due.
    let queue = landing_queue(state, facts);
    let behind = queue
        .iter()
        .position(|id| *id == task.id)
        .is_some_and(|place| place > 0);
    if !busy && !landed && !nothing_to_merge && !behind && rules::ready_to_land(task).is_ok() {
        let policy = land_policy(input.config, state, facts, task);
        let land = Step::Land {
            task: task.id.clone(),
            policy,
        };
        return match policy {
            MergePolicy::Auto => Some(land),
            // The checks are the forge's to report. A local landing has no forge
            // to ask, so its checks are the hand-in's own report, which
            // `ready_to_land` already read and accepted. With a forge, the
            // landing is what opens the pull request, so a task with none yet
            // is landed to get one (it waits there); once one is open the
            // landing waits only while its checks run, and runs again when they
            // settle: green merges, red is recorded as a failed `ci` gate.
            MergePolicy::Checks if facts.local => Some(land),
            MergePolicy::Checks => match pr {
                // The forge could not be asked: nothing is decided from it.
                None => None,
                // A conflicting pull request has no checks because of the
                // conflict: land it, and the landing records the clash.
                Some(pr) if pr.open && pr.conflicting => Some(land),
                // The pull request is not at the commit the landing would push
                // (a reopened and re-reviewed task, a push that never
                // happened): whatever verdict its checks have is about work
                // that will not land, and only a landing pushes the tip. Land
                // it, and the landing waits on the new commit's own checks.
                Some(pr) if pr.open && pull_request_behind_tip(facts, task, pr) => Some(land),
                Some(pr) if pr.open && pr.checks.is_none() => {
                    // Checks exist now: a card that says there are none is stale.
                    if !pr.checks_none_reported
                        && let Some(ask) = gate::open_no_checks_card(state, &task.id)
                    {
                        return Some(Step::ChecksStuckClose {
                            task: task.id.clone(),
                            ask: ask.to_string(),
                        });
                    }
                    // A person who said `land anyway` released the wait.
                    if gate::checks_land_anyway(state, task) {
                        Some(land)
                    } else if let Some(rerun) = rerun_checks_step(facts, task, pr) {
                        Some(rerun)
                    } else {
                        checks_stuck_step(state, facts, task, pr)
                    }
                }
                Some(_) => Some(land),
            },
            MergePolicy::Ask => {
                if approval_matches(task, facts.tip(&task.id)) {
                    Some(land)
                } else if already_asked(state, task) {
                    // Said once already: a pass must not repeat itself.
                    None
                } else {
                    let body = if facts.local {
                        needs_you_body_local(&task.id)
                    } else {
                        needs_you_body(&task.id, pr.and_then(|pr| pr.number))
                    };
                    Some(Step::NeedsYou {
                        task: task.id.clone(),
                        body,
                    })
                }
            }
        };
    }
    // A review that failed is the loop's own work: another attempt while the
    // rounds it may use are left, and a person's card once they are spent. This
    // is what keeps a run from going quiet on a `Needs you` row nobody can act
    // on.
    if let Some(step) = after_failed_review(input, task, phase, running, max_running) {
        return Some(step);
    }
    // A queued task whose dependencies have all landed is the `--after` wait
    // releasing, and the concurrency cap is what keeps one repository from
    // running every task of the plan at once.
    if task.status != TaskStatus::Queued || !matches!(phase, Phase::ToDo | Phase::Queued) {
        return None;
    }
    // A task that was only added, not started, waits for a person's Start (or the
    // coordinator's, on their word): no pass begins it. A task queued before
    // holds existed was never held, so it starts as it always did.
    if task.held {
        return None;
    }
    // A dropped dependency never lands: one card per dependency asks the person
    // what to do, instead of the task waiting for ever without a word.
    for dep in &task.deps {
        let dropped = state
            .tasks
            .get(dep)
            .is_some_and(|found| found.status == TaskStatus::Dropped);
        if dropped
            && !state
                .asks
                .contains_key(&(task.id.clone(), gate::dep_dropped_ask(dep)))
        {
            return Some(Step::DepDropped {
                task: task.id.clone(),
                dep: dep.clone(),
                body: gate::dep_dropped_body(&task.id, dep),
            });
        }
    }
    if !deps_landed(state, task) {
        return None;
    }
    // A task a person reopened reads Queued until its agent starts on the
    // worktree it has: not over a worker that is still live on it. With no slot
    // free, or a host start that failed, it stays Queued and the next pass
    // tries again, so the board never shows Working with no agent.
    if task
        .latest_attempt()
        .is_some_and(|attempt| attempt.reopened)
        && facts.is_live(&task.id)
    {
        return None;
    }
    // A start spawns a worker and reads how many are alive: with the host
    // unreadable it is not planned, and the next pass tries again.
    if facts.live_unknown {
        return None;
    }
    // Declared paths are a hint, not a lock: two tasks that name the same file
    // run together, and a real clash is caught when the second one lands. Order
    // between tasks comes from their declared dependencies.
    if *running >= max_running {
        return None;
    }
    *running += 1;
    Some(Step::Start {
        task: task.id.clone(),
    })
}

/// What a task whose review failed is owed now, if anything.
///
/// The two answers are exclusive: rounds left sends the task back to an agent,
/// and rounds spent asks a person. Neither is planned twice for one failure —
/// the send-back records the new attempt, which is the next pass's newest
/// attempt, and the card is recognised by the ask that carries its choices.
fn after_failed_review(
    input: &Input<'_>,
    task: &Task,
    phase: Phase,
    running: &mut u32,
    max_running: u32,
) -> Option<Step> {
    let state = input.state;
    if task.status != TaskStatus::Failed {
        return None;
    }
    // A person who took the failure as it is has answered it: the next step is
    // the land path (pull request, then CI), never another attempt or a card.
    if rules::accepted_after_failure(task) {
        return None;
    }
    // A task a person stopped is the person's to pick up again: the stop is the
    // last word on the attempt, so the engine does not send it back one pass
    // later behind their back. Shepherdr's rule is the same — a stopped agent
    // reads Needs you and waits (`agents.py:170`, M7a §5).
    if task
        .latest_attempt()
        .is_some_and(|attempt| attempt.stopped && attempt.report.is_none())
    {
        return None;
    }
    let attempt = task.latest_attempt()?.n;
    // A landing that clashed with work that landed after the task was cut is
    // not a review failure: it goes back at once and spends no review round.
    let (next, conflict, allowed) = failed_next(
        state,
        task,
        input.config.review.rounds,
        input.config.review.must_fix,
    )?;
    match next {
        // A send-back is a spawn, so it takes a slot. An agent still listed as
        // live on the task does not hold it back: the attempt ended on a
        // hand-in that was judged, and a worker idle in its pane stays listed
        // as live until something closes it. Waiting for it would leave the
        // redo undone for ever, and a worker that redoes the work on its own
        // cannot hand it in, because the next attempt does not exist. The
        // spawn closes the old worker as it archives the attempt it replaces.
        // Only a task that is mid-step (Working or Merging) waits.
        Next::SendBack => {
            if matches!(phase, Phase::Working | Phase::Merging) {
                return None;
            }
            // A send-back is a spawn: not while the host cannot be asked.
            if input.facts.live_unknown {
                return None;
            }
            // A send-back that did not start is a person's to start: one card
            // saying so is what keeps a broken host from costing a spawn a
            // pass, every pass, with nobody told.
            let marker = gate::send_back_failure_prefix(&task.id, attempt);
            if already_told(state, &task.id, &marker) {
                return None;
            }
            if *running >= max_running {
                return None;
            }
            *running += 1;
            Some(Step::SendBack {
                task: task.id.clone(),
                attempt,
            })
        }
        // The card is recorded once — the verdict decision normally writes it,
        // and this covers a failure that reached the log any other way — and it
        // is planned until it can be answered: the choices are an ask, which is
        // what a board answers through the API.
        Next::Escalate => {
            // A landing failure has its own card: the attempt may already
            // carry the review's `review-out-<n>` card (taken as it is), and
            // sharing its id would plan nothing.
            let (ask, body) = if conflict {
                let rounds = gate::failed_landing_rounds(task);
                (
                    gate::landing_spent_ask(attempt, rounds),
                    gate::landing_spent_body(task, attempt, rounds),
                )
            } else {
                (
                    gate::rounds_spent_ask(attempt),
                    gate::rounds_spent_body(
                        task,
                        attempt,
                        gate::failed_review_rounds(task),
                        allowed,
                    ),
                )
            };
            if state.asks.contains_key(&(task.id.clone(), ask.clone())) {
                return None;
            }
            Some(Step::Escalate {
                task: task.id.clone(),
                body,
                ask,
                default_action: gate::ESCALATION_ACTION.to_string(),
            })
        }
    }
}

/// What a failed task is owed next: the step, whether the failure was a landing
/// clash, and the rounds allowed. `None` when no failure is owed anything.
fn failed_next(
    state: &RunState,
    task: &Task,
    rounds: u32,
    must_fix: crate::event::Severity,
) -> Option<(Next, bool, u32)> {
    let attempt = task.latest_attempt()?.n;
    let conflict = rules::landing_conflict(task) || rules::ci_failed(task);
    if !conflict {
        gate::latest_failed_review(task)?;
    }
    // The allowance is the configured one plus every round a person granted by
    // answering this task's card, so one answer buys one attempt.
    let allowed = gate::allowance(state, task, rounds);
    let next = if conflict {
        // A landing send-back spends a worker and a reviewer run too, so it is
        // capped like a review round: once the allowance is spent a person
        // decides, with the same card and the same choices.
        if gate::failed_landing_rounds(task) >= allowed {
            Next::Escalate
        } else {
            Next::SendBack
        }
    } else {
        match gate::after_failure(task, allowed, must_fix) {
            // A stall the coordinator answered with another round goes back.
            Next::Escalate if gate::retry_granted_for(state, task, attempt) => Next::SendBack,
            next => next,
        }
    };
    Some((next, conflict, allowed))
}

/// Whether a failed task is queued to go back by itself: the engine owes it a
/// send-back (rounds left, nobody stopped or accepted it, no "did not start"
/// card) and the run is not paused. Such a task waits for a free worker slot and
/// is nobody's to act on, so a board reads it as going back, never Needs you.
pub fn going_back(
    state: &RunState,
    task: &Task,
    rounds: u32,
    must_fix: crate::event::Severity,
) -> bool {
    if state.paused || task.status != TaskStatus::Failed || rules::accepted_after_failure(task) {
        return false;
    }
    let Some(attempt) = task.latest_attempt() else {
        return false;
    };
    if attempt.stopped && attempt.report.is_none() {
        return false;
    }
    if already_told(
        state,
        &task.id,
        &gate::send_back_failure_prefix(&task.id, attempt.n),
    ) {
        return false;
    }
    matches!(
        failed_next(state, task, rounds, must_fix),
        Some((Next::SendBack, _, _))
    )
}

/// Whether an escalation for `task` whose body begins with `marker` is recorded.
fn already_told(state: &RunState, task: &str, marker: &str) -> bool {
    state.escalations.iter().any(|escalation| {
        escalation.task.as_deref() == Some(task) && escalation.body.starts_with(marker)
    })
}

/// How many tasks count as running: one per task an agent is live on, or whose
/// task status is working (see `is_running`).
///
/// A task that reported and waits on its review, its merge or the landing queue
/// is not running an agent any more, so it frees its slot even though the board
/// reads it as Working; its worktree is still held, which is a different limit
/// shprd does not need yet.
fn running_count(state: &RunState, facts: &Facts, phases: &BTreeMap<String, Phase>) -> u32 {
    state
        .tasks
        .iter()
        .filter(|(id, task)| is_running(id, task, facts, phases))
        .count()
        .try_into()
        .unwrap_or(u32::MAX)
}

/// Whether one task counts as running.
///
/// A task in `Merging` counts only while an agent is live on it.
///
/// A task whose derived phase is `NeedsYou` holds no slot, even while its agent
/// is still there: an agent that stopped, or went idle without handing in,
/// is waiting for a person, and counting it would starve the queue behind it.
fn is_running(id: &str, task: &Task, facts: &Facts, phases: &BTreeMap<String, Phase>) -> bool {
    match phases.get(id) {
        Some(Phase::NeedsYou) => false,
        // The board reads a handed-in task that waits on its review, its merge
        // or the landing queue as Working too, with no agent on it. Only a
        // worker holds a slot (a task at status Working, or one with a live
        // agent), which is what the start cap counts (`queued_for_slot`):
        // counting the waiting ones here would leave the
        // planner at "full" while the cap says free, and nothing would start.
        Some(Phase::Working) => matches!(task.status, TaskStatus::Working) || facts.is_live(id),
        // A task whose pull request waits on CI has no agent working on it, so
        // it holds no slot; one whose agent is live (a CI fix) still does.
        Some(Phase::Merging) => facts.is_live(id),
        // A task that is Ready or Done is finished with its agent, whatever pane
        // the host still lists for it: an idle pane of a handed-in task would
        // otherwise hold a start slot until something closed it.
        Some(Phase::Ready | Phase::Done) => false,
        _ => facts.is_live(id) || task.status == TaskStatus::Working,
    }
}

/// Whether a task hands in work that passed its own checks and has no review
/// request for that attempt.
///
/// The check report is the worker's own word that it ran the project's gates and
/// they exited zero, which is what `rules::ready_to_land` also demands. A request
/// already in the log means a reviewer is out, so the pass leaves it alone; a
/// verdict moves the task out of `Reported`, so it is not reviewable either.
/// Whether any attempt in the run had a review requested.
fn run_reviewed(state: &RunState) -> bool {
    state.tasks.values().any(|task| {
        task.attempts
            .iter()
            .any(|attempt| !attempt.reviews.is_empty())
    })
}

/// The start of the card a task held for review-off carries; it is also the
/// marker that keeps the card to one per task.
pub fn review_off_prefix(task: &str) -> String {
    format!("{task} is held, not reviewed: ")
}

fn awaiting_review(task: &Task) -> bool {
    if task.status != TaskStatus::Reported {
        return false;
    }
    let Some(attempt) = task.latest_attempt() else {
        return false;
    };
    if !attempt.reviews.is_empty() {
        return false;
    }
    let Some(report) = &attempt.report else {
        return false;
    };
    report.status == ReportStatus::Completed
        && !report.checks.is_empty()
        && report.checks.iter().all(|check| check.exit_code == Some(0))
}

/// The attempt of `task` a review is still owed for, if there is one.
///
/// A review was asked for and no review gate result is recorded, so the task
/// sits in `Reported` until the reviewer's file is decided, however long the
/// reviewer takes. Every actor that decides a review asks this before it does —
/// the planner, the service's verdict step and the watchdog — so one review is
/// never decided twice, whichever of them notices the file first.
pub fn awaiting_verdict(task: &Task) -> Option<u32> {
    if task.status != TaskStatus::Reported {
        return None;
    }
    let attempt = task.latest_attempt()?;
    let decided = attempt
        .gates
        .iter()
        .any(|gate| gate.gate == crate::gate::REVIEW_GATE);
    (!attempt.reviews.is_empty() && !decided).then_some(attempt.n)
}

/// Whether an unreadable findings file for this task's current review was
/// already escalated.
///
/// The escalation is the record that a person has been told. A file rewritten
/// after it is read again by the planner (`Facts::rewritten_findings`); a person
/// can also run `shprd agent review-verdict`. Only an escalation recorded after the
/// latest review request counts: `review --again` starts a new review, and its
/// findings must be read even though an earlier review of the same attempt was
/// escalated.
pub fn invalid_findings_escalated(state: &RunState, task: &Task) -> bool {
    invalid_findings_escalated_at(state, task).is_some()
}

/// When the latest unreadable-findings escalation for this task's current
/// review was recorded (milliseconds since the epoch), if there is one.
///
/// Same rule as [`invalid_findings_escalated`]; a findings file modified after
/// this moment is a rewrite the engine has not read yet.
pub fn invalid_findings_escalated_at(state: &RunState, task: &Task) -> Option<u64> {
    let marker = crate::review::invalid_findings_prefix(&task.id);
    let since = task
        .latest_attempt()
        .and_then(|attempt| attempt.reviews.last())
        .map_or(0, |request| request.seq);
    state
        .escalations
        .iter()
        .filter(|escalation| {
            escalation.seq > since
                && escalation.task.as_deref() == Some(task.id.as_str())
                && escalation.body.starts_with(&marker)
        })
        .map(|escalation| escalation.at_ms)
        .max()
}

/// Whether every task `task` waits for has landed.
fn deps_landed(state: &RunState, task: &Task) -> bool {
    task.deps.iter().all(|dep| {
        state.tasks.get(dep).is_some_and(|found| {
            found.status == TaskStatus::Integrated
                || (found.status == TaskStatus::Dropped
                    && gate::dep_start_anyway(state, &task.id, dep))
        })
    })
}

/// The merge policy the land step applies to one task.
///
/// A task that touched a protected path is the person's to accept, whatever the
/// merge policy says. This is the one place that rule lives: the tick's land
/// step and the board's "will the engine land this by itself" both read it.
pub fn effective_policy(configured: MergePolicy, protected: bool) -> MergePolicy {
    if protected {
        MergePolicy::Ask
    } else {
        configured
    }
}

/// The merge policy the land step applies to `task`, from the pass's [`Facts`].
///
/// The branch a landing writes is the run's integration branch when the
/// repository has no forge (`facts.local`) and the base branch otherwise; the
/// configured policy is asked about that branch, and a protected task is `ask`.
/// The planner and the board's snapshot both call this with the same facts, so
/// they cannot judge a task by different branches or protected lists.
pub fn land_policy(
    config: &crate::config::Config,
    state: &RunState,
    facts: &Facts,
    task: &Task,
) -> MergePolicy {
    let target = state.run.as_ref().map(|run| {
        if facts.local {
            run.integration_branch.as_str()
        } else {
            run.base_branch.as_str()
        }
    });
    let configured = match target {
        Some(target) => config.land.policy_for(target),
        None => config.land.policy_for(""),
    };
    effective_policy(configured, facts.protected.contains(&task.id))
}

/// Why `task`'s pull request has no checks verdict, in words a person reads.
fn checks_why(pr: &PrFacts) -> String {
    if pr.checks_none_reported {
        String::from("its pull request has no checks (no CI, or no workflow matches it)")
    } else if pr.checks_unfinished.is_empty() {
        String::from("its pull request's checks have not finished")
    } else {
        format!(
            "its pull request's checks have not finished: {}",
            pr.checks_unfinished.join(", ")
        )
    }
}

/// The commit a landing of `task` would push: the branch tip this pass read,
/// or the commit its review saw when no tip was read.
///
/// It is the commit an approval and a review are judged at
/// ([`rules::may_land`]), so it is also the one a stuck-checks card names.
fn landing_head<'a>(facts: &'a Facts, task: &'a Task) -> Option<&'a str> {
    facts.tip(&task.id).or_else(|| rules::reviewed_head(task))
}

/// Whether `pr` is at a commit that a landing of `task` would replace.
///
/// The forge's checks then say nothing about the work that would land: a
/// landing is the only thing that pushes a task branch, so waiting on the old
/// head is a wait with no end (a task re-reviewed at a new commit, whose pull
/// request still shows the old one). `false` when either commit is unknown:
/// nothing is concluded from a fact nobody has.
fn pull_request_behind_tip(facts: &Facts, task: &Task, pr: &PrFacts) -> bool {
    let (Some(head), Some(tip)) = (pr.head.as_deref(), landing_head(facts, task)) else {
        return false;
    };
    let head = head.trim();
    let tip = tip.trim();
    // A head the forge did not name is not "another commit": it is nothing to
    // conclude from.
    !head.is_empty() && !tip.is_empty() && !same_commit(head, tip)
}

/// Whether the wait for `pr`'s checks has outlasted its bound at this pass.
///
/// "No checks" gets the short grace only before a person has said `keep
/// waiting` at this commit: after that, the long bound applies, so the card does
/// not return every five minutes.
fn checks_overdue(state: &RunState, facts: &Facts, task: &Task, pr: &PrFacts) -> bool {
    let Some(since) = pr.checks_since_ms else {
        return false;
    };
    let head = landing_head(facts, task).or(pr.head.as_deref());
    let kept = head.is_some_and(|head| gate::checks_kept_waiting(state, &task.id, head) > 0);
    let bound = if pr.checks_none_reported && !kept {
        gate::NO_CHECKS_GRACE_MS
    } else {
        gate::CHECKS_WAIT_MS
    };
    facts.now_ms.saturating_sub(since) >= bound
}

/// The rerun owed for a pull request whose checks were only cancelled (a job
/// no runner picked up), while the bound lasts.
///
/// A runner shortage is not the person's to settle, so no card is raised for it
/// until [`gate::MAX_CHECKS_RERUNS`] reruns at this commit are spent.
fn rerun_checks_step(facts: &Facts, task: &Task, pr: &PrFacts) -> Option<Step> {
    if pr.checks_cancelled.is_empty() || pr.checks_reruns >= gate::MAX_CHECKS_RERUNS {
        return None;
    }
    let head = landing_head(facts, task).or(pr.head.as_deref())?;
    Some(Step::RerunChecks {
        task: task.id.clone(),
        number: pr.number?,
        head: head.to_string(),
        checks: pr.checks_cancelled.clone(),
        attempt: pr.checks_reruns + 1,
    })
}

/// The card owed for a pull request whose checks have had no verdict for too
/// long, once: none while one is open, and a later one only after a `keep
/// waiting` answer and another bound (the service re-arms `checks_since_ms`).
fn checks_stuck_step(state: &RunState, facts: &Facts, task: &Task, pr: &PrFacts) -> Option<Step> {
    if !checks_overdue(state, facts, task, pr) {
        return None;
    }
    // Named after the commit the task would land, which is the one `land
    // anyway` is compared with ([`gate::checks_land_anyway`]): a card named
    // after an older head of the pull request could not be answered.
    let head = landing_head(facts, task).or(pr.head.as_deref())?;
    if gate::checks_card_open(state, &task.id, head) {
        return None;
    }
    let n = gate::next_checks_stuck_number(state, &task.id, head);
    Some(Step::ChecksStuck {
        task: task.id.clone(),
        ask: gate::checks_stuck_ask(head, n),
        body: gate::checks_stuck_body(&task.id, &checks_why(pr)),
    })
}

/// What a merging task waits for, when it waits on its pull request's checks:
/// the words the board shows in place of a bare "Landing".
///
/// `None` when the land step is not waiting on checks (or the pass has no forge
/// facts for it), so the caller keeps its own word.
pub fn land_wait_reason(
    config: &crate::config::Config,
    state: &RunState,
    facts: &Facts,
    task: &Task,
) -> Option<String> {
    if facts.local || land_policy(config, state, facts, task) != MergePolicy::Checks {
        return None;
    }
    let pr = facts.pr(&task.id)?;
    // A pull request behind the tip is landed, not waited on: the row says
    // Landing, because this pass pushes the tip and judges its checks.
    if !pr.open
        || pr.checks.is_some()
        || pull_request_behind_tip(facts, task, pr)
        || gate::checks_land_anyway(state, task)
    {
        return None;
    }
    let head = landing_head(facts, task).or(pr.head.as_deref())?;
    let mut line = format!("Waiting: {}", checks_why(pr));
    if gate::checks_card_open(state, &task.id, head) {
        line.push_str("; a card asks what to do");
    } else if !checks_overdue(state, facts, task, pr) {
        line.push_str("; a card follows if they do not settle");
    }
    Some(line)
}

/// Whether the land step holds `task` for the person's Accept, decided from the
/// pass's facts: the one decision the planner and the board share.
pub fn awaits_person_from(
    config: &crate::config::Config,
    state: &RunState,
    facts: &Facts,
    task: &Task,
) -> bool {
    awaits_person(
        land_policy(config, state, facts, task),
        task,
        facts.tip(&task.id),
    )
}

/// Whether the land step holds `task` for the person's Accept right now: the
/// policy asks and no approval names the commit the landing would push.
///
/// `tip` is the task branch's tip as last read, the commit a landing pushes
/// (see [`rules::may_land`]); an unread tip is never approved. The board's
/// snapshot reads this, so a task the land step holds is For you with an
/// Accept, and one an approval released reads as the engine's.
pub fn awaits_person(policy: MergePolicy, task: &Task, tip: Option<&str>) -> bool {
    policy == MergePolicy::Ask && !approval_matches(task, tip)
}

/// Whether a person's approval lets `task` land at `tip`: the approval names
/// that commit and [`rules::may_land`] allows landing it, so an approval of a
/// tip the review never saw releases nothing.
pub fn approval_matches(task: &Task, tip: Option<&str>) -> bool {
    tip.is_some_and(|tip| rules::approved_at(task, tip) && rules::may_land(task, tip).is_ok())
}

/// The accepted tasks waiting to land, in the order they were accepted.
///
/// A task is in the queue when a person's Accept names the commit its review
/// saw (an Accept of an older commit says nothing, so a task that moved leaves
/// the queue), it passes [`rules::ready_to_land`], its branch tip is not past
/// that commit, and it has work to land. The head lands first; the rest wait
/// for it, so landings never overlap and each starts from the base the
/// previous one left.
pub fn landing_queue(state: &RunState, facts: &Facts) -> Vec<TaskId> {
    let mut queued: Vec<(u64, &Task)> = state
        .tasks
        .values()
        .filter(|task| {
            !matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped)
                && task.nothing_to_merge.is_none()
                && !task.pr.as_ref().is_some_and(|pr| pr.merged)
                && rules::ready_to_land(task).is_ok()
                && !facts.held_at_tip(task)
                && rules::reviewed_head(task).is_some_and(|head| rules::approved_at(task, head))
        })
        .filter_map(|task| Some((*state.accepted_at.get(&task.id)?, &**task)))
        .collect();
    queued.sort_by_key(|(seq, task)| (*seq, task.id.clone()));
    queued
        .into_iter()
        .map(|(_, task)| task.id.clone())
        .collect()
}

/// The short form of a commit id, for a line a person reads.
pub fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// Whether two commit ids name the same commit: equal, or one is a prefix of
/// the other of at least 7 hex characters (a worker's report may carry the
/// short form of the full SHA an approval records). Case-insensitive; an
/// empty string never matches, and a prefix match needs hex.
pub fn same_commit(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if !a.is_empty() && a == b {
        return true;
    }
    let hex = |s: &str| s.len() >= 7 && s.bytes().all(|c| c.is_ascii_hexdigit());
    if !hex(a) || !hex(b) {
        return false;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    long[..short.len()].eq_ignore_ascii_case(short)
}

/// Whether this task's `ask` was already recorded, so a pass says it once.
///
/// The comparison is on what every such message shares — "`<task>` is ready to
/// land" — rather than the whole body: the body names the pull request's number
/// when the forge has one, and a pull request a human opened between two passes
/// would otherwise turn one question into two.
fn already_asked(state: &RunState, task: &Task) -> bool {
    let marker = needs_you_prefix(&task.id);
    state.escalations.iter().any(|escalation| {
        escalation.task.as_deref() == Some(task.id.as_str())
            && escalation.body.starts_with(&marker)
            // A card the person dismissed asks nothing any more, so a later
            // readiness (a redo, a send-back that finished) needs a card of its
            // own, or the row waits with nothing to press. A card the engine
            // retired itself ended with the cause it named, and is not re-asked
            // while that record stands.
            && (!state.dismissed_needs.contains(&escalation.seq)
                || state.retired_needs.contains(&escalation.seq))
    })
}

/// Whether the person was already told that `task`'s branch moved after its
/// latest review: a card raised about an earlier review does not count, so a
/// later attempt that moves again is told again.
fn already_told_moved(state: &RunState, task: &Task) -> bool {
    let markers = [
        needs_you_body_moved(&task.id),
        needs_you_body_unpinned(&task.id),
        needs_you_body_unreadable(&task.id),
    ];
    let since = task
        .latest_attempt()
        .and_then(|attempt| attempt.reviews.last())
        .map(|request| request.seq)
        .unwrap_or(0);
    state.escalations.iter().any(|escalation| {
        escalation.task.as_deref() == Some(task.id.as_str())
            && markers.contains(&escalation.body)
            && escalation.seq > since
    })
}

/// What a person is told when a passed task's branch is not at the commit that
/// was reviewed and its worker has exited, so the land is held.
pub fn needs_you_body_moved(task: &str) -> String {
    format!(
        "{task} has new commits after its review and will not land by itself: press Reopen (or Drop) on the task in the Tasks pane"
    )
}

/// What a person is told when a passed task's branch tip cannot be read, so the
/// land is held and no review of "the new commits" can be offered.
pub fn needs_you_body_unreadable(task: &str) -> String {
    format!(
        "{task}'s branch tip cannot be read, so it will not land by itself: check that its branch still exists, or drop it in the Tasks pane"
    )
}

/// Whether the latest attempt's review cannot be tied to a commit: it was
/// recorded before heads were kept and the hand-in named no commit.
fn review_unpinned(task: &Task) -> bool {
    rules::reviewed_head(task).is_none()
        && task
            .latest_attempt()
            .is_some_and(|attempt| !attempt.reviews.is_empty())
}

/// What a person is told when a passed task's review cannot be pinned to a
/// commit, so the land is held: no commit was written after the review.
pub fn needs_you_body_unpinned(task: &str) -> String {
    format!(
        "{task}'s review cannot be pinned to a commit, so it will not land by itself: press Reopen (or Drop) on the task in the Tasks pane"
    )
}

/// What every `needs you` message for `task` begins with.
pub fn needs_you_prefix(task: &str) -> String {
    format!("{task} is ready to land")
}

/// What a human is told when a ready task's `ask` has no forge to approve on.
///
/// A local landing has no pull request, so the only approval path is shprd's
/// own: the message must not send the reader to a forge. The person reads it in the
/// desktop (a toast, the chat, the status bar, the row), where nobody types a
/// command, so it names the Accept button, not `shprd approve` (SHPR-83). The words
/// after the prefix are the only thing that changed: the prefix is the marker.
pub fn needs_you_body_local(task: &str) -> String {
    format!(
        "{}: Review and Accept it in the Tasks pane",
        needs_you_prefix(task)
    )
}

/// What a human is told when a ready task's policy is `ask`.
///
/// The decision is made in the Tasks pane, whatever the task's pull request, so
/// the words name only what to press there: the forge is not a second place to
/// accept (the number stays in the signature for callers that have one).
pub fn needs_you_body(task: &str, _number: Option<u64>) -> String {
    format!(
        "{} and its merge policy asks: Review and Accept it in the Tasks pane",
        needs_you_prefix(task)
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::config::{Land, Tick};
    use crate::event::{Actor, CheckReport, Event, EventKind, ReportStatus, ReviewSource};
    use crate::state::RunState;

    fn ev(seq: u64, kind: EventKind) -> Event {
        Event {
            seq,
            at_ms: seq * 1000,
            actor: Actor::Engine,
            kind,
        }
    }

    fn started(seq: u64) -> Event {
        ev(
            seq,
            EventKind::RunStarted {
                run_id: "r1".to_string(),
                repo: "/repo".to_string(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m8".to_string(),
            },
        )
    }

    fn added(seq: u64, id: &str, deps: &[&str]) -> Event {
        ev(
            seq,
            EventKind::TaskAdded {
                task: id.to_string(),
                title: format!("task {id}"),
                scope: vec![format!("src/{id}")],
                acceptance: vec!["it works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: deps.iter().map(|dep| (*dep).to_string()).collect(),
            },
        )
    }

    fn spawned(seq: u64, id: &str, attempt: u32) -> Event {
        ev(
            seq,
            EventKind::Spawned {
                task: id.to_string(),
                attempt,
                agent: "claude".to_string(),
                model: Some("m1".to_string()),
                worktree: format!("/wt/{id}"),
                branch: format!("shprd/r1/{id}"),
            },
        )
    }

    /// A hand-in with one passing check and a commit.
    fn reported(seq: u64, id: &str, attempt: u32) -> Event {
        ev(
            seq,
            EventKind::Reported {
                task: id.to_string(),
                attempt,
                status: ReportStatus::Completed,
                summary: "done".to_string(),
                tests: vec!["cargo test".to_string()],
                checks: vec![CheckReport {
                    gate: "tests".to_string(),
                    command: "cargo test".to_string(),
                    exit_code: Some(0),
                    output_tail: "ok".to_string(),
                    pre_existing: None,
                }],
                changed_paths: vec![format!("src/{id}/x.rs")],
                commit: Some(format!("{id}-commit")),
                skills_used: Vec::new(),
                proofs: Vec::new(),
            },
        )
    }

    fn review_requested(seq: u64, id: &str, attempt: u32) -> Event {
        ev(
            seq,
            EventKind::ReviewRequested {
                task: id.to_string(),
                attempt,
                reviewer: "codex".to_string(),
                degraded: false,
                note: None,
                head: None,
            },
        )
    }

    fn review_passed(seq: u64, id: &str, attempt: u32, request_seq: u64) -> Event {
        ev(
            seq,
            EventKind::GatePassed {
                task: id.to_string(),
                attempt,
                gate: "review".to_string(),
                findings: Vec::new(),
                source: Some(ReviewSource {
                    reviewer: "codex".to_string(),
                    findings_sha256:
                        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                            .to_string(),
                    request_seq,
                }),
            },
        )
    }

    fn review_failed(seq: u64, id: &str, attempt: u32, request_seq: u64) -> Event {
        review_failed_with(
            seq,
            id,
            attempt,
            request_seq,
            &format!("the {id} retry loses work"),
        )
    }

    /// A failed review whose one major finding is titled `title`.
    fn review_failed_with(
        seq: u64,
        id: &str,
        attempt: u32,
        request_seq: u64,
        title: &str,
    ) -> Event {
        ev(
            seq,
            EventKind::GateFailed {
                task: id.to_string(),
                attempt,
                gate: "review".to_string(),
                findings: vec![crate::event::Finding {
                    severity: crate::event::Severity::Major,
                    title: title.to_string(),
                    location: None,
                    detail: String::from("the batch is dropped on a retry"),
                }],
                source: Some(ReviewSource {
                    reviewer: "codex".to_string(),
                    findings_sha256:
                        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                            .to_string(),
                    request_seq,
                }),
            },
        )
    }

    fn gated(seq: u64, id: &str, attempt: u32, gate: &str) -> Event {
        ev(
            seq,
            EventKind::GatePassed {
                task: id.to_string(),
                attempt,
                gate: gate.to_string(),
                findings: Vec::new(),
                source: None,
            },
        )
    }

    fn integrated(seq: u64, id: &str) -> Event {
        ev(
            seq,
            EventKind::Integrated {
                task: id.to_string(),
                commits: vec![format!("{id}-commit")],
            },
        )
    }

    fn escalated(seq: u64, task: &str, body: &str) -> Event {
        ev(
            seq,
            EventKind::Escalated {
                task: Some(task.to_string()),
                body: body.to_string(),
                default_action: "wait for a human".to_string(),
            },
        )
    }

    fn folded(events: &[Event]) -> RunState {
        RunState::fold(events).unwrap_or_else(|err| panic!("the fixture does not fold: {err}"))
    }

    /// A run with `ids` added, each depending on nothing.
    fn run_with(ids: &[&str]) -> Vec<Event> {
        let mut log = vec![started(1)];
        for (index, id) in ids.iter().enumerate() {
            log.push(added(2 + index as u64, id, &[]));
        }
        log
    }

    /// A task driven from added to ready to land, in one attempt.
    fn ready_log(id: &str) -> Vec<Event> {
        vec![
            started(1),
            added(2, id, &[]),
            spawned(3, id, 1),
            reported(4, id, 1),
            review_requested(5, id, 1),
            review_passed(6, id, 1, 5),
        ]
    }

    /// The config a pass runs under: `merge`, and `max_running` slots.
    fn config(merge: MergePolicy, max_running: u32) -> Config {
        Config {
            land: Land {
                merge,
                protected: Vec::new(),
            },
            tick: Tick {
                max_running,
                ..Tick::default()
            },
            review: crate::config::Review {
                rounds: 2,
                ..Config::default().review
            },
            ..Config::default()
        }
    }

    fn phases(state: &RunState) -> BTreeMap<String, Phase> {
        state
            .tasks
            .iter()
            .map(|(id, task)| (id.clone(), Phase::of(task.status)))
            .collect()
    }

    /// Plans a pass over `state` with `facts` under `config`, with the engine
    /// reviewing a hand-in when `review` says so.
    fn plan_with(state: &RunState, facts: &Facts, config: &Config, review: bool) -> Vec<Step> {
        plan(&Input {
            state,
            phases: &phases(state),
            facts,
            config,
            review,
        })
    }

    /// Facts in which `id`'s branch tip was read at `sha`.
    fn tipped(id: &str, sha: &str) -> Facts {
        let mut facts = Facts::default();
        facts.tips.insert(id.to_string(), sha.to_string());
        facts
    }

    /// Plans a pass with review off, which is what most rules are about.
    fn plan_for(state: &RunState, facts: &Facts, config: &Config) -> Vec<Step> {
        plan_with(state, facts, config, false)
    }

    /// A task added with a scope of its own.
    fn added_scoped(seq: u64, id: &str, scope: &str) -> Event {
        ev(
            seq,
            EventKind::TaskAdded {
                task: id.to_string(),
                title: format!("task {id}"),
                scope: vec![scope.to_string()],
                acceptance: vec!["it works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
        )
    }

    #[test]
    fn the_task_most_others_wait_on_starts_first() {
        // One slot. SHP-9 is added first and nothing waits on it; SHP-30
        // is waited on by SHP-31 and, through it, SHP-32.
        let log = vec![
            started(1),
            added(2, "SHP-9", &[]),
            added(3, "SHP-30", &[]),
            added(4, "SHP-31", &["SHP-30"]),
            added(5, "SHP-32", &["SHP-31"]),
        ];
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 1));
        assert_eq!(
            steps,
            vec![Step::Start {
                task: "SHP-30".to_string()
            }]
        );
    }

    #[test]
    fn a_held_task_is_left_alone_until_it_is_released_and_an_old_one_still_starts() {
        let hold = |seq, task: &str, held| {
            ev(
                seq,
                EventKind::TaskHold {
                    task: task.to_string(),
                    held,
                },
            )
        };
        let starts = |log: &[Event]| -> Vec<String> {
            plan_for(
                &folded(log),
                &Facts::default(),
                &config(MergePolicy::Ask, 3),
            )
            .iter()
            .filter_map(|step| match step {
                Step::Start { task } => Some(task.clone()),
                _ => None,
            })
            .collect()
        };
        // SHP-1 was queued before holds existed, SHP-2 was only added, SHP-3 was
        // added and started: no hold for the first and third.
        let mut log = vec![
            started(1),
            added(2, "SHP-1", &[]),
            added(3, "SHP-2", &[]),
            hold(4, "SHP-2", true),
            added(5, "SHP-3", &[]),
        ];
        assert_eq!(starts(&log), ["SHP-1", "SHP-3"]);
        // Released, it starts like any other.
        log.push(hold(6, "SHP-2", false));
        assert_eq!(starts(&log), ["SHP-1", "SHP-2", "SHP-3"]);
    }

    #[test]
    fn queued_tasks_start_in_numeric_not_string_id_order() {
        // Added in one batch, so the same moment: only the id breaks the tie.
        let mut log = run_with(&["SHP-29", "SHP-3", "SHP-30"]);
        for event in &mut log[1..] {
            event.at_ms = 5000;
        }
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 2));
        let started: Vec<_> = steps
            .iter()
            .filter_map(|step| match step {
                Step::Start { task } => Some(task.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(started, ["SHP-3", "SHP-29"]);
        assert_eq!(
            super::start_order(&state)
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["SHP-3", "SHP-29", "SHP-30"]
        );
    }

    #[test]
    fn a_retry_of_a_task_in_progress_outranks_dependents() {
        let log = vec![
            started(1),
            added(2, "SHP-5", &[]),
            added(3, "SHP-6", &[]),
            added(4, "SHP-7", &["SHP-6"]),
            spawned(5, "SHP-5", 1),
        ];
        let state = folded(&log);
        let order: Vec<_> = super::start_order(&state)
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(order, ["SHP-5", "SHP-6", "SHP-7"]);
    }

    #[test]
    fn tasks_with_overlapping_paths_start_in_the_same_pass() {
        let log = vec![
            started(1),
            added_scoped(2, "T1", "calc"),
            spawned(3, "T1", 1),
            added_scoped(4, "T4", "calc/ops.py"),
            added_scoped(5, "T5", "README.md"),
            added_scoped(6, "T7", "README.md"),
        ];
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 4));
        assert_eq!(
            steps,
            vec![
                Step::Start {
                    task: "T4".to_string()
                },
                Step::Start {
                    task: "T5".to_string()
                },
                Step::Start {
                    task: "T7".to_string()
                },
            ]
        );
    }

    #[test]
    fn a_task_beside_a_handed_in_task_on_the_same_paths_starts() {
        let log = vec![
            started(1),
            added_scoped(2, "T6", "src/T6"),
            spawned(3, "T6", 1),
            reported(4, "T6", 1),
            added_scoped(5, "T7", "src/T6/y.rs"),
        ];
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 4));
        assert!(
            steps
                .iter()
                .any(|step| matches!(step, Step::Start { task } if task == "T7")),
            "{steps:?}"
        );
    }

    #[test]
    fn a_working_task_that_needs_you_holds_no_slot() {
        // Bug 15: two workers, one slot each of two. T1's agent is gone (or idle
        // without handing in), so its derived phase is NeedsYou: T5 may start.
        let log = vec![
            started(1),
            added(2, "T1", &[]),
            spawned(3, "T1", 1),
            added(4, "T2", &[]),
            spawned(5, "T2", 1),
            added(6, "T5", &[]),
        ];
        let state = folded(&log);
        let mut phases = phases(&state);
        let mut facts = Facts::default();
        facts.live.insert("T1".to_string());
        facts.live.insert("T2".to_string());
        let input = |phases: &BTreeMap<String, Phase>| {
            plan(&Input {
                state: &state,
                phases,
                facts: &facts,
                config: &config(MergePolicy::Ask, 2),
                review: false,
            })
        };
        assert!(input(&phases).is_empty(), "both slots are held");
        phases.insert("T1".to_string(), Phase::NeedsYou);
        assert_eq!(
            input(&phases),
            vec![Step::Start {
                task: "T5".to_string()
            }]
        );
    }

    #[test]
    fn handed_in_tasks_the_board_reads_as_working_hold_no_slot() {
        // SHP-69: a handed-in task waiting on its review, its merge or the
        // landing queue reads Working on the board though no agent is on it.
        // The start cap counts workers (`spawn::queued_for_slot`: tasks at
        // status Working), so these must not fill the planner's slots: with two
        // such tasks and two slots, a queued task, and one added since, start.
        let log = vec![
            started(1),
            added(2, "T1", &[]),
            spawned(3, "T1", 1),
            reported(4, "T1", 1),
            added(5, "T2", &[]),
            spawned(6, "T2", 1),
            reported(7, "T2", 1),
            added(8, "T3", &[]),
            added(9, "T4", &[]),
        ];
        let state = folded(&log);
        let mut phases = phases(&state);
        phases.insert("T1".to_string(), Phase::Working);
        phases.insert("T2".to_string(), Phase::Working);
        let steps: Vec<Step> = plan(&Input {
            state: &state,
            phases: &phases,
            facts: &Facts::default(),
            config: &config(MergePolicy::Ask, 2),
            review: false,
        })
        .into_iter()
        .filter(|step| matches!(step, Step::Start { .. }))
        .collect();
        assert_eq!(
            steps,
            vec![
                Step::Start {
                    task: "T3".to_string()
                },
                Step::Start {
                    task: "T4".to_string()
                },
            ]
        );
    }

    #[test]
    fn a_ready_task_whose_pane_is_still_listed_holds_no_slot() {
        // A handed-in task's pane may still be listed by the host for a while.
        // Its work is done, so it must not hold a start slot that way.
        let log = vec![
            started(1),
            added(2, "T1", &[]),
            spawned(3, "T1", 1),
            reported(4, "T1", 1),
            added(5, "T5", &[]),
        ];
        let state = folded(&log);
        let mut phases = phases(&state);
        assert_eq!(phases["T1"], Phase::Ready, "{phases:?}");
        let mut facts = Facts::default();
        facts.live.insert("T1".to_string());
        let input = |phases: &BTreeMap<String, Phase>| {
            plan(&Input {
                state: &state,
                phases,
                facts: &facts,
                config: &config(MergePolicy::Ask, 1),
                review: false,
            })
        };
        assert!(
            input(&phases)
                .iter()
                .any(|step| matches!(step, Step::Start { task } if task == "T5")),
            "a ready task's idle pane holds no slot: {:?}",
            input(&phases)
        );
        // An agent still working is a different fact: the slot is held.
        phases.insert("T1".to_string(), Phase::Working);
        assert!(
            !input(&phases)
                .iter()
                .any(|step| matches!(step, Step::Start { .. })),
            "a working task holds its slot: {:?}",
            input(&phases)
        );
    }

    #[test]
    fn a_dismissed_card_does_not_silence_a_later_attempt() {
        // The card raised for the first readiness was dismissed; the task is
        // still ready. The pass asks again, or the row waits with nothing to
        // press. A dismissed card is history, not an answer.
        let log = ready_log("A");
        let body = needs_you_body("A", None);
        let mut asked = log;
        asked.push(escalated(7, "A", &body));
        let mut state = folded(&asked);
        assert!(
            !plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 4))
                .iter()
                .any(|step| matches!(step, Step::NeedsYou { .. })),
            "one card per readiness"
        );
        let seq = state
            .escalations
            .first()
            .map(|escalation| escalation.seq)
            .unwrap_or_else(|| panic!("the fixture holds no escalation"));
        state.dismissed_needs.insert(seq);
        assert!(
            plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 4))
                .iter()
                .any(|step| matches!(step, Step::NeedsYou { .. })),
            "a dismissed card is asked again"
        );
    }

    #[test]
    fn a_queued_task_whose_dependency_landed_starts() {
        // A is done: spawned, handed in, gated and integrated. B waits for it.
        let log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
            review_requested(5, "A", 1),
            review_passed(5, "A", 1, 5),
            integrated(6, "A"),
            added(7, "B", &["A"]),
        ];
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 4));
        assert_eq!(
            steps,
            vec![Step::Start {
                task: "B".to_string()
            }]
        );
    }

    #[test]
    fn a_queued_task_whose_dependency_has_not_landed_waits() {
        let mut log = run_with(&["A"]);
        log.push(added(3, "B", &["A"]));
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 4));
        // A starts; B waits for it to land.
        assert_eq!(
            steps,
            vec![Step::Start {
                task: "A".to_string()
            }]
        );
    }

    #[test]
    fn the_concurrency_cap_stops_a_pass_at_its_limit() {
        // Three queued tasks, one slot: one starts, and it is the first by id.
        let state = folded(&run_with(&["A", "B", "C"]));
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 1));
        assert_eq!(
            steps,
            vec![Step::Start {
                task: "A".to_string()
            }]
        );
    }

    #[test]
    fn running_tasks_count_against_the_cap() {
        let mut log = run_with(&["A", "B"]);
        log.push(spawned(4, "A", 1));
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 1));
        assert!(steps.is_empty(), "A already runs, so B waits: {steps:?}");
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 2));
        assert_eq!(
            steps,
            vec![Step::Start {
                task: "B".to_string()
            }]
        );
    }

    #[test]
    fn merging_tasks_without_a_live_agent_hold_no_slot() {
        let state = folded(&run_with(&["A", "B", "C", "D"]));
        let mut phases = phases(&state);
        for id in ["A", "B", "C"] {
            phases.insert(id.to_string(), Phase::Merging);
        }
        let cfg = config(MergePolicy::Checks, 3);
        let run = |facts: &Facts| {
            plan(&Input {
                state: &state,
                phases: &phases,
                facts,
                config: &cfg,
                review: false,
            })
        };
        let steps = run(&Facts::default());
        assert!(
            steps.contains(&Step::Start {
                task: "D".to_string()
            }),
            "D starts while A-C wait on CI: {steps:?}"
        );
        let mut live = Facts::default();
        live.live.insert("A".to_string());
        live.live.insert("B".to_string());
        live.live.insert("C".to_string());
        let steps = run(&live);
        assert!(
            !steps.iter().any(|s| matches!(s, Step::Start { .. })),
            "three live Merging agents fill the cap: {steps:?}"
        );
    }

    #[test]
    fn a_live_agent_counts_against_the_cap_even_when_the_fold_says_nothing() {
        let state = folded(&run_with(&["A", "B"]));
        let mut facts = Facts::default();
        facts.live.insert("A".to_string());
        let steps = plan_for(&state, &facts, &config(MergePolicy::Ask, 1));
        assert!(steps.is_empty(), "{steps:?}");
    }

    fn paused(seq: u64) -> Event {
        ev(seq, EventKind::RunPaused)
    }

    fn resumed(seq: u64) -> Event {
        ev(seq, EventKind::RunResumed)
    }

    #[test]
    fn a_paused_run_starts_and_lands_nothing_and_a_resumed_one_picks_up() {
        // A queued task to start and a ready task to land, in one run.
        let mut log = ready_log("A");
        log.push(added(7, "B", &[]));
        let cfg = config(MergePolicy::Auto, 4);
        let facts = Facts::default();

        let before = plan_for(&folded(&log), &facts, &cfg);
        assert_eq!(before.len(), 2, "{before:?}");

        log.push(paused(8));
        let state = folded(&log);
        assert!(state.paused);
        assert_eq!(plan_for(&state, &facts, &cfg), Vec::new());

        log.push(resumed(9));
        let state = folded(&log);
        assert!(!state.paused);
        assert_eq!(plan_for(&state, &facts, &cfg), before);
    }

    #[test]
    fn a_paused_run_still_decides_a_review_in_flight() {
        let mut log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
        ];
        log.push(paused(5));
        let state = folded(&log);
        let steps = plan_with(
            &state,
            &Facts::default(),
            &config(MergePolicy::Auto, 4),
            true,
        );
        assert_eq!(
            steps,
            vec![Step::Review {
                task: "A".to_string()
            }]
        );
    }

    #[test]
    fn an_auto_policy_lands_a_ready_task() {
        let state = folded(&ready_log("A"));
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert_eq!(
            steps,
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Auto,
            }]
        );
    }

    #[test]
    fn a_task_flagged_for_a_protected_path_waits_for_accept_under_auto() {
        let state = folded(&ready_log("A"));
        let mut facts = Facts {
            local: true,
            ..Facts::default()
        };
        facts.protected.insert("A".to_string());
        for policy in [MergePolicy::Auto, MergePolicy::Checks] {
            let steps = plan_for(&state, &facts, &config(policy, 4));
            assert!(
                matches!(steps.as_slice(), [Step::NeedsYou { task, .. }] if task == "A"),
                "{policy:?}: {steps:?}"
            );
        }
    }

    #[test]
    fn a_local_checks_policy_lands_on_the_hand_ins_own_report() {
        // A repository with no forge has no CI to ask: the checks policy reads
        // the hand-in's passing report, which `ready_to_land` already accepted.
        let state = folded(&ready_log("A"));
        let facts = Facts {
            local: true,
            ..Facts::default()
        };
        let steps = plan_for(&state, &facts, &config(MergePolicy::Checks, 4));
        assert_eq!(
            steps,
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Checks,
            }]
        );
    }

    #[test]
    fn a_checks_policy_waits_for_the_forge_to_report_success() {
        let state = folded(&ready_log("A"));
        let mut facts = Facts::default();
        facts.prs.insert(
            "A".to_string(),
            PrFacts {
                open: true,
                merged: false,
                checks: None,
                head: Some("A-commit".to_string()),
                number: Some(7),
                ..Default::default()
            },
        );
        let steps = plan_for(&state, &facts, &config(MergePolicy::Checks, 4));
        assert!(steps.is_empty(), "checks are still running: {steps:?}");

        // A red verdict runs the landing, which records the failed check and
        // never merges; only a pending verdict is waited out.
        facts.prs.get_mut("A").expect("inserted").checks = Some(false);
        let steps = plan_for(&state, &facts, &config(MergePolicy::Checks, 4));
        assert_eq!(steps.len(), 1, "{steps:?}");

        facts.prs.get_mut("A").expect("inserted").checks = Some(true);
        let steps = plan_for(&state, &facts, &config(MergePolicy::Checks, 4));
        assert_eq!(
            steps,
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Checks,
            }]
        );
    }

    #[test]
    fn a_checks_policy_opens_the_pull_request_when_there_is_none() {
        // The landing is what opens the pull request, so a task with none yet
        // is landed to get one; the forge being unreachable decides nothing.
        let state = folded(&ready_log("A"));
        let mut facts = Facts::default();
        facts.prs.insert("A".to_string(), PrFacts::default());
        let steps = plan_for(&state, &facts, &config(MergePolicy::Checks, 4));
        assert_eq!(
            steps,
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Checks,
            }]
        );
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Checks, 4));
        assert!(steps.is_empty(), "{steps:?}");
    }

    #[test]
    fn an_ask_policy_says_it_once_and_never_lands_itself() {
        let log = ready_log("A");
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 4));
        let body = needs_you_body("A", None);
        assert_eq!(
            steps,
            vec![Step::NeedsYou {
                task: "A".to_string(),
                body: body.clone(),
            }]
        );

        // Once the escalation is recorded, the same pass says nothing.
        let mut asked = log;
        asked.push(escalated(7, "A", &body));
        let state = folded(&asked);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 4));
        assert!(steps.is_empty(), "the ask was already recorded: {steps:?}");
    }

    #[test]
    fn an_ask_is_not_repeated_when_the_pull_request_number_arrives() {
        // The first pass asked before the forge had a number; the second knows
        // it. That is one question, not two.
        let log = ready_log("A");
        let state = folded(&log);
        let first = plan_for(&state, &Facts::default(), &config(MergePolicy::Ask, 4));
        let Step::NeedsYou { body, .. } = first.into_iter().next().expect("an ask") else {
            panic!("the ask policy says so");
        };
        let mut asked = log;
        asked.push(escalated(7, "A", &body));
        let state = folded(&asked);
        let mut facts = Facts::default();
        facts.prs.insert(
            "A".to_string(),
            PrFacts {
                open: true,
                merged: false,
                checks: None,
                head: Some("A-commit".to_string()),
                number: Some(12),
                ..Default::default()
            },
        );
        let steps = plan_for(&state, &facts, &config(MergePolicy::Ask, 4));
        assert!(steps.is_empty(), "already asked: {steps:?}");
    }

    #[test]
    fn a_protected_base_branch_asks_even_under_auto() {
        let state = folded(&ready_log("A"));
        let mut config = config(MergePolicy::Auto, 4);
        config.land.protected = vec!["main".to_string()];
        let steps = plan_for(&state, &Facts::default(), &config);
        assert!(
            matches!(steps.as_slice(), [Step::NeedsYou { .. }]),
            "{steps:?}"
        );
    }

    #[test]
    fn a_local_landing_is_judged_by_the_branch_it_writes() {
        // A local landing writes the run's integration branch, so that is the
        // branch the protected list is asked about. Asking about `main` would
        // turn `auto` into `ask` for every task of every local run.
        let state = folded(&ready_log("A"));
        let facts = Facts {
            local: true,
            ..Facts::default()
        };
        let mut config = config(MergePolicy::Auto, 4);
        config.land.protected = vec!["main".to_string(), "master".to_string()];
        let steps = plan_for(&state, &facts, &config);
        assert_eq!(
            steps,
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Auto,
            }],
            "integration/m8 is not protected: {steps:?}"
        );
        // The branch it writes is what is judged, so protecting that one asks.
        config.land.protected = vec!["integration/m8".to_string()];
        let steps = plan_for(&state, &facts, &config);
        assert!(
            matches!(steps.as_slice(), [Step::NeedsYou { .. }]),
            "{steps:?}"
        );
    }

    #[test]
    fn a_forge_landing_is_judged_by_the_pull_requests_base() {
        let state = folded(&ready_log("A"));
        let mut config = config(MergePolicy::Auto, 4);
        config.land.protected = vec!["main".to_string()];
        // The pull request is opened into the base branch, so a forge landing
        // into `main` is a landing into a protected branch.
        let steps = plan_for(&state, &Facts::default(), &config);
        assert!(
            matches!(steps.as_slice(), [Step::NeedsYou { .. }]),
            "{steps:?}"
        );
    }

    #[test]
    fn a_settled_findings_file_is_decided_once() {
        // A reviewer was asked and has written its file; the pass decides it.
        let log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
            review_requested(5, "A", 1),
        ];
        let state = folded(&log);
        let mut facts = Facts::default();
        facts.settled_findings.insert("A".to_string());
        let steps = plan_with(&state, &facts, &config(MergePolicy::Auto, 4), true);
        assert_eq!(
            steps,
            vec![Step::Verdict {
                task: "A".to_string()
            }]
        );

        // The recorded gate is the record that stops a second decision.
        let mut decided = log;
        decided.push(gated(6, "A", 1, "review"));
        let state = folded(&decided);
        let steps = plan_with(&state, &facts, &config(MergePolicy::Auto, 4), true);
        assert!(steps.is_empty(), "already decided: {steps:?}");
    }

    #[test]
    fn an_escalated_findings_file_is_read_again_once_rewritten() {
        let body = format!("{}bad", crate::review::invalid_findings_prefix("A"));
        let log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
            review_requested(5, "A", 1),
            escalated(6, "A", &body),
        ];
        let state = folded(&log);
        let mut facts = Facts::default();
        facts.settled_findings.insert("A".to_string());
        let cfg = config(MergePolicy::Auto, 4);
        let steps = plan_with(&state, &facts, &cfg, true);
        assert!(steps.is_empty(), "left for a person: {steps:?}");
        facts.rewritten_findings.insert("A".to_string());
        let steps = plan_with(&state, &facts, &cfg, true);
        assert_eq!(
            steps,
            vec![Step::Verdict {
                task: "A".to_string()
            }]
        );
    }

    #[test]
    fn a_findings_file_still_being_written_is_not_decided() {
        let log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
            review_requested(5, "A", 1),
        ];
        let state = folded(&log);
        let steps = plan_with(
            &state,
            &Facts::default(),
            &config(MergePolicy::Auto, 4),
            true,
        );
        assert!(steps.is_empty(), "the file has not settled: {steps:?}");
    }

    #[test]
    fn a_verdict_is_not_planned_for_a_review_nobody_requested() {
        // Findings left over from an earlier review must not decide an attempt
        // whose review was never dispatched.
        let log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
        ];
        let state = folded(&log);
        let mut facts = Facts::default();
        facts.settled_findings.insert("A".to_string());
        let steps = plan_with(&state, &facts, &config(MergePolicy::Auto, 4), false);
        assert!(
            !steps
                .iter()
                .any(|step| matches!(step, Step::Verdict { .. })),
            "{steps:?}"
        );
    }

    #[test]
    fn a_protected_checks_task_is_held_then_lands_once_approved() {
        // SHP-35's case: merge = checks, a protected path, no approval. The
        // land step holds it (so the board must say For you); an approval of
        // its head makes the very same step land it.
        let mut facts = Facts {
            local: true,
            ..Facts::default()
        };
        facts.protected.insert("A".to_string());
        facts.tips.insert("A".to_string(), "A-commit".to_string());
        let cfg = config(MergePolicy::Checks, 4);
        let mut log = ready_log("A");
        let held = plan_for(&folded(&log), &facts, &cfg);
        assert!(
            matches!(held.as_slice(), [Step::NeedsYou { task, .. }] if task == "A"),
            "{held:?}"
        );
        let state = folded(&log);
        let task = state.tasks.get("A").expect("task A");
        let policy = effective_policy(MergePolicy::Checks, true);
        assert!(awaits_person(policy, task, None), "the board reads this");

        log.push(Event {
            seq: 8,
            at_ms: 8_000,
            actor: Actor::Human,
            kind: EventKind::TaskApproved {
                task: "A".to_string(),
                number: 0,
                head_sha: "A-commit".to_string(),
            },
        });
        let state = folded(&log);
        let task = state.tasks.get("A").expect("task A");
        assert!(!awaits_person(policy, task, Some("A-commit")));
        assert!(
            awaits_person(policy, task, None),
            "an unread tip is never approved"
        );
        let landed = plan_for(&state, &facts, &cfg);
        assert_eq!(
            landed,
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Ask,
            }]
        );
    }

    #[test]
    fn an_approved_ask_lands_itself() {
        let mut log = ready_log("A");
        log.push(ev(
            7,
            EventKind::TaskPrOpened {
                task: "A".to_string(),
                number: 7,
                url: "https://example.invalid/pull/7".to_string(),
                head: "shprd/r1/A".to_string(),
            },
        ));
        log.push(Event {
            seq: 8,
            at_ms: 8_000,
            actor: Actor::Human,
            kind: EventKind::TaskApproved {
                task: "A".to_string(),
                number: 7,
                head_sha: "A-commit".to_string(),
            },
        });
        let state = folded(&log);
        // The approval names the branch tip, which the review saw.
        let steps = plan_for(
            &state,
            &tipped("A", "A-commit"),
            &config(MergePolicy::Ask, 4),
        );
        assert_eq!(
            steps,
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Ask,
            }]
        );
    }

    fn short_report_commit_log(approved: &str) -> Vec<Event> {
        let mut log = ready_log("A");
        for event in &mut log {
            if let EventKind::Reported { commit, .. } = &mut event.kind {
                *commit = Some("c1dc924".to_string());
            }
        }
        log.push(ev(
            7,
            EventKind::TaskPrOpened {
                task: "A".to_string(),
                number: 7,
                url: "https://example.invalid/pull/7".to_string(),
                head: "shprd/r1/A".to_string(),
            },
        ));
        log.push(Event {
            seq: 8,
            at_ms: 8_000,
            actor: Actor::Human,
            kind: EventKind::TaskApproved {
                task: "A".to_string(),
                number: 7,
                head_sha: approved.to_string(),
            },
        });
        log
    }

    #[test]
    fn a_short_report_commit_matches_the_full_approved_sha() {
        let full = "c1dc9247e7eea8e38d5f0505722f1472384d5688";
        let log = short_report_commit_log(full);
        let steps = plan_for(
            &folded(&log),
            &tipped("A", full),
            &config(MergePolicy::Ask, 4),
        );
        assert_eq!(
            steps,
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Ask,
            }]
        );
        // Same first 6 characters, a different commit: no landing.
        let log = short_report_commit_log("c1dc92ffffffffffffffffffffffffffffffffff");
        let steps = plan_for(
            &folded(&log),
            &tipped("A", full),
            &config(MergePolicy::Ask, 4),
        );
        assert!(!steps.iter().any(|s| matches!(s, Step::Land { .. })));
    }

    #[test]
    fn same_commit_rules() {
        let full = "c1dc9247e7eea8e38d5f0505722f1472384d5688";
        assert!(same_commit("c1dc924", full));
        assert!(same_commit("C1DC924", full));
        assert!(same_commit(full, "c1dc924"));
        assert!(!same_commit("c1dc92", full));
        assert!(!same_commit("", full));
        assert!(!same_commit("", ""));
        assert!(!same_commit("c1dc925", full));
    }

    #[test]
    fn a_pull_request_merged_outside_shprd_is_recorded_as_landed() {
        let mut log = ready_log("A");
        log.push(ev(
            7,
            EventKind::TaskPrOpened {
                task: "A".to_string(),
                number: 7,
                url: "https://example.invalid/pull/7".to_string(),
                head: "shprd/r1/A".to_string(),
            },
        ));
        let state = folded(&log);
        let mut facts = Facts::default();
        facts.prs.insert(
            "A".to_string(),
            PrFacts {
                open: false,
                merged: true,
                checks: Some(true),
                head: Some("A-commit".to_string()),
                number: Some(7),
                ..Default::default()
            },
        );
        let steps = plan_for(&state, &facts, &config(MergePolicy::Auto, 4));
        assert_eq!(
            steps,
            vec![Step::MarkLanded {
                task: "A".to_string(),
                outcome: LandOutcome::AlreadyMerged,
                head: Some("A-commit".to_string()),
                number: Some(7),
            }]
        );
    }

    #[test]
    fn a_merged_task_is_not_marked_twice() {
        let mut log = ready_log("A");
        log.push(ev(
            7,
            EventKind::TaskLanded {
                task: "A".to_string(),
                base: "main".to_string(),
                head: "A-commit".to_string(),
                number: Some(7),
                outcome: LandOutcome::AlreadyMerged,
            },
        ));
        let state = folded(&log);
        let mut facts = Facts::default();
        facts.prs.insert(
            "A".to_string(),
            PrFacts {
                open: false,
                merged: true,
                checks: Some(true),
                head: Some("A-commit".to_string()),
                number: Some(7),
                ..Default::default()
            },
        );
        let steps = plan_for(&state, &facts, &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "{steps:?}");
    }

    #[test]
    fn a_merged_pull_request_whose_head_is_unknown_still_marks_the_task() {
        // A forge that reports the merge but no head is still a merge: the
        // task's own work has landed.
        let state = folded(&ready_log("A"));
        let mut facts = Facts::default();
        facts.prs.insert(
            "A".to_string(),
            PrFacts {
                open: false,
                merged: true,
                ..PrFacts::default()
            },
        );
        let steps = plan_for(&state, &facts, &config(MergePolicy::Ask, 4));
        assert!(matches!(
            steps.as_slice(),
            [Step::MarkLanded {
                outcome: LandOutcome::AlreadyMerged,
                ..
            }]
        ));
    }

    #[test]
    fn a_task_whose_branch_had_nothing_to_merge_is_not_landed_again() {
        // The landing found nothing of the branch's own to merge, so nothing
        // moved — and a pass must not record that same fact every tick.
        let mut log = ready_log("A");
        log.push(ev(
            7,
            EventKind::TaskLanded {
                task: "A".to_string(),
                base: "main".to_string(),
                head: "A-commit".to_string(),
                number: None,
                outcome: LandOutcome::NothingToMerge,
            },
        ));
        let state = folded(&log);
        assert_eq!(
            state
                .tasks
                .get("A")
                .and_then(|task| task.nothing_to_merge.as_deref()),
            Some("A-commit")
        );
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "nothing is left to land: {steps:?}");
    }

    #[test]
    fn a_task_whose_agent_committed_after_the_review_is_not_landed() {
        let state = folded(&ready_log("A"));
        let mut facts = Facts::default();
        facts.live.insert("A".to_string());
        facts.moved.insert("A".to_string());
        let steps = plan_for(&state, &facts, &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "its agent is working again: {steps:?}");
    }

    #[test]
    fn a_passed_task_that_moved_and_exited_raises_one_card() {
        let state = folded(&ready_log("A"));
        let mut facts = Facts::default();
        facts.moved.insert("A".to_string());
        // The tip read, and is past the review: "new commits", not "unreadable".
        facts
            .tips
            .insert("A".to_string(), "later-commit".to_string());
        let steps = plan_for(&state, &facts, &config(MergePolicy::Auto, 4));
        assert!(
            matches!(&steps[..], [Step::NeedsYou { body, .. }] if *body == needs_you_body_moved("A")),
            "{steps:?}"
        );
        // Told once: the card on the log after this review is not raised again.
        let mut log = ready_log("A");
        log.push(escalated(7, "A", &needs_you_body_moved("A")));
        let steps = plan_for(&folded(&log), &facts, &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "{steps:?}");
    }

    /// [`ready_log`] whose review request names the commit its diff ended at.
    fn reviewed_at_log(id: &str, reviewed: &str) -> Vec<Event> {
        let mut log = ready_log(id);
        for event in &mut log {
            if let EventKind::ReviewRequested { head, .. } = &mut event.kind {
                *head = Some(reviewed.to_string());
            }
        }
        log
    }

    #[test]
    fn may_land_compares_the_reviewed_head_with_the_live_tip() {
        // The hand-in named `A-commit`, but the reviewer's diff ended at
        // `R-commit`: the review is of `R-commit`, and only that tip may land.
        // Comparing the review with the hand-in instead would pass a tip the
        // reviewer never saw (review finding of SHP-93 a4).
        let state = folded(&reviewed_at_log("A", "R-commit"));
        let task = state.tasks.get("A").expect("task A");
        assert_eq!(rules::reviewed_head(task), Some("R-commit"));
        assert!(rules::may_land(task, "R-commit").is_ok());
        assert!(matches!(
            rules::may_land(task, "A-commit"),
            Err(rules::RuleError::MovedAfterReview { .. })
        ));
        assert!(matches!(
            rules::may_land(task, "later00"),
            Err(rules::RuleError::MovedAfterReview { .. })
        ));
    }

    #[test]
    fn a_review_recorded_without_its_head_stands_for_the_hand_in_commit() {
        let state = folded(&ready_log("A"));
        let task = state.tasks.get("A").expect("task A");
        assert_eq!(rules::reviewed_head(task), Some("A-commit"));
        assert!(rules::may_land(task, "A-commit").is_ok());
        assert!(rules::may_land(task, "B-commit").is_err());
    }

    #[test]
    fn a_pull_request_at_the_reviewed_commit_does_not_land_a_tip_past_it() {
        // Why the landing head is the tip and not the pull request's head: the
        // land step force-pushes the tip and merges it. A pull request still at
        // the reviewed commit while the tip is ahead must not land, under any
        // policy, even when nothing else marked the task as moved.
        let state = folded(&reviewed_at_log("A", "R-commit"));
        let mut facts = tipped("A", "later00");
        facts.prs.insert(
            "A".to_string(),
            PrFacts {
                open: true,
                checks: Some(true),
                head: Some("R-commit".to_string()),
                number: Some(4),
                ..PrFacts::default()
            },
        );
        assert!(facts.moved.is_empty());
        for policy in [MergePolicy::Auto, MergePolicy::Checks, MergePolicy::Ask] {
            let steps = plan_for(&state, &facts, &config(policy, 4));
            assert!(
                matches!(&steps[..], [Step::NeedsYou { body, .. }] if *body == needs_you_body_moved("A")),
                "{policy:?}: {steps:?}"
            );
        }
    }

    #[test]
    fn an_override_accepts_only_the_attempt_and_gate_it_answered() {
        // The person answered a card about one attempt's failed review; it
        // accepts that failure, not a later attempt's or another gate's (S42).
        let bound = |attempt: Option<u32>, gate: Option<&str>| {
            let mut log = overridden_approved_log("A");
            for event in &mut log {
                if let EventKind::Override {
                    attempt: a,
                    gate: g,
                    ..
                } = &mut event.kind
                {
                    *a = attempt;
                    *g = gate.map(str::to_string);
                }
            }
            let state = folded(&log);
            rules::accepted_after_failure(state.tasks.get("A").expect("task A"))
        };
        assert!(bound(None, None), "an unbound override keeps its old reach");
        assert!(bound(Some(3), Some("review")));
        assert!(!bound(Some(2), Some("review")), "a card about attempt 2");
        assert!(!bound(Some(3), Some("ci")), "a card about another gate");
    }

    #[test]
    fn an_accepted_failure_does_not_land_a_tip_past_its_review() {
        // A person's acceptance of a failed review is of the commit the review
        // saw; commits written after it were never looked at (audit S42).
        let state = folded(&overridden_approved_log("A"));
        let task = state.tasks.get("A").expect("task A");
        assert!(rules::ready_to_land(task).is_ok());
        assert!(rules::may_land(task, "A-commit").is_ok());
        assert!(matches!(
            rules::may_land(task, "later00"),
            Err(rules::RuleError::MovedAfterReview { .. })
        ));
        // The planner holds it and tells the person, as for a passed task.
        let mut facts = tipped("A", "later00");
        facts.moved.insert("A".to_string());
        let steps = plan_for(&state, &facts, &config(MergePolicy::Ask, 4));
        assert!(
            matches!(&steps[..], [Step::NeedsYou { body, .. }] if *body == needs_you_body_moved("A")),
            "{steps:?}"
        );
    }

    #[test]
    fn an_approval_releases_the_land_only_at_the_reviewed_tip() {
        // The tip is what a landing pushes: an approval and a review of the
        // same tip release it, and an approval of a tip past the review does
        // not, whatever head the pull request shows.
        let mut log = ready_log("A");
        log.push(Event {
            seq: 8,
            at_ms: 8_000,
            actor: Actor::Human,
            kind: EventKind::TaskApproved {
                task: "A".to_string(),
                number: 0,
                head_sha: "A-commit".to_string(),
            },
        });
        let state = folded(&log);
        let task = state.tasks.get("A").expect("task A");
        assert!(approval_matches(task, Some("A-commit")));
        assert!(!approval_matches(task, Some("B-commit")));
        assert!(!approval_matches(task, None));

        let mut facts = Facts::default();
        facts.tips.insert("A".to_string(), "A-commit".to_string());
        // A pull request left at another head (an earlier attempt's) does not
        // hold a land whose tip is the reviewed and approved commit.
        facts.prs.insert(
            "A".to_string(),
            PrFacts {
                open: true,
                checks: Some(true),
                head: Some("0ld0ld0".to_string()),
                number: Some(4),
                ..PrFacts::default()
            },
        );
        let steps = plan_for(&state, &facts, &config(MergePolicy::Ask, 4));
        assert!(
            matches!(steps.as_slice(), [Step::Land { task, .. }] if task == "A"),
            "{steps:?}"
        );
    }

    /// Two ready tasks, `B` accepted before `A`, both approved at their own
    /// commit.
    fn two_accepted_log() -> Vec<Event> {
        let mut log = vec![started(1), added(2, "A", &[]), added(3, "B", &[])];
        for (n, id) in [(4, "A"), (5, "B")] {
            log.push(spawned(n, id, 1));
        }
        for (n, id) in [(6, "A"), (7, "B")] {
            log.push(reported(n, id, 1));
        }
        for (n, id) in [(8, "A"), (9, "B")] {
            log.push(review_requested(n, id, 1));
        }
        log.push(review_passed(10, "A", 1, 8));
        log.push(review_passed(11, "B", 1, 9));
        for (seq, id) in [(20, "B"), (21, "A")] {
            log.push(Event {
                seq,
                at_ms: seq * 1_000,
                actor: Actor::Human,
                kind: EventKind::TaskApproved {
                    task: id.to_string(),
                    number: 0,
                    head_sha: format!("{id}-commit"),
                },
            });
        }
        log
    }

    #[test]
    fn accepted_tasks_land_one_at_a_time_in_the_order_accepted() {
        let state = folded(&two_accepted_log());
        let mut facts = Facts::default();
        facts.tips.insert("A".to_string(), "A-commit".to_string());
        facts.tips.insert("B".to_string(), "B-commit".to_string());
        assert_eq!(landing_queue(&state, &facts), vec!["B", "A"]);
        let steps = plan_for(&state, &facts, &config(MergePolicy::Ask, 4));
        let lands: Vec<&str> = steps
            .iter()
            .filter_map(|step| match step {
                Step::Land { task, .. } => Some(task.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(lands, vec!["B"], "{steps:?}");
    }

    #[test]
    fn the_next_accepted_task_lands_once_the_head_has_landed() {
        let mut log = two_accepted_log();
        log.push(Event {
            seq: 30,
            at_ms: 30_000,
            actor: Actor::Engine,
            kind: EventKind::TaskLanded {
                task: "B".to_string(),
                number: Some(1),
                head: "B-commit".to_string(),
                outcome: LandOutcome::Merged,
                base: String::from("main"),
            },
        });
        let state = folded(&log);
        let mut facts = Facts::default();
        facts.tips.insert("A".to_string(), "A-commit".to_string());
        assert_eq!(landing_queue(&state, &facts), vec!["A"]);
        let steps = plan_for(&state, &facts, &config(MergePolicy::Ask, 4));
        assert!(
            matches!(steps.as_slice(), [Step::Land { task, .. }] if task == "A"),
            "{steps:?}"
        );
    }

    #[test]
    fn a_task_whose_branch_moved_leaves_the_queue_so_it_cannot_block_it() {
        let state = folded(&two_accepted_log());
        let mut facts = Facts::default();
        facts.tips.insert("B".to_string(), "later00".to_string());
        facts.moved.insert("B".to_string());
        facts.tips.insert("A".to_string(), "A-commit".to_string());
        assert_eq!(landing_queue(&state, &facts), vec!["A"]);
    }

    #[test]
    fn a_task_that_committed_after_the_review_and_exited_is_not_landed() {
        let state = folded(&ready_log("A"));
        let mut facts = Facts::default();
        facts.moved.insert("A".to_string());
        let steps = plan_for(&state, &facts, &config(MergePolicy::Auto, 4));
        assert!(
            steps.iter().all(|step| !matches!(step, Step::Land { .. })),
            "{steps:?}"
        );
    }

    #[test]
    fn a_passed_task_lands_while_its_worker_pane_is_merely_busy() {
        // Background shells left running after the hand-in keep the pane busy;
        // the commit is the reviewed one, so nothing is being written.
        let state = folded(&ready_log("A"));
        let mut facts = Facts::default();
        facts.live.insert("A".to_string());
        let mut phases = phases(&state);
        phases.insert("A".to_string(), Phase::Working);
        let steps = plan(&Input {
            state: &state,
            phases: &phases,
            facts: &facts,
            config: &config(MergePolicy::Auto, 4),
            review: false,
        });
        assert_eq!(
            steps,
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Auto,
            }]
        );
    }

    #[test]
    fn a_handed_in_task_is_reviewed_once() {
        let log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
        ];
        let state = folded(&log);
        let steps = plan_with(
            &state,
            &Facts::default(),
            &config(MergePolicy::Auto, 4),
            true,
        );
        assert_eq!(
            steps,
            vec![Step::Review {
                task: "A".to_string()
            }],
            "the engine reviews the hand-in"
        );

        // The request is the record that stops the next pass asking again.
        let mut asked = log;
        asked.push(review_requested(5, "A", 1));
        let state = folded(&asked);
        let steps = plan_with(
            &state,
            &Facts::default(),
            &config(MergePolicy::Auto, 4),
            true,
        );
        assert!(steps.is_empty(), "the review is already out: {steps:?}");
    }

    #[test]
    fn a_hand_in_whose_checks_failed_is_not_reviewed() {
        let mut failed = reported(4, "A", 1);
        if let EventKind::Reported { checks, .. } = &mut failed.kind {
            checks[0].exit_code = Some(1);
        }
        let log = vec![started(1), added(2, "A", &[]), spawned(3, "A", 1), failed];
        let state = folded(&log);
        let steps = plan_with(
            &state,
            &Facts::default(),
            &config(MergePolicy::Auto, 4),
            true,
        );
        assert!(
            steps.is_empty(),
            "a failed check is not a hand-in: {steps:?}"
        );
    }

    #[test]
    fn a_hand_in_is_not_reviewed_when_no_reviewer_is_configured() {
        // With review off (no reviewer, or no rounds) there is nothing to
        // start: the clean hand-in passes on its checks, recorded as a skip,
        // rather than failing a review step every tick.
        let log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
        ];
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert_eq!(
            steps,
            vec![Step::SkipReview {
                task: "A".to_string()
            }]
        );
    }

    /// A run that reviewed an earlier hand-in and now finds review off holds the
    /// task and says so on a card, once, rather than passing it silently.
    #[test]
    fn review_off_in_a_run_with_reviews_on_record_raises_a_card_once() {
        let log = vec![
            started(1),
            added(2, "A", &[]),
            added(3, "B", &[]),
            spawned(4, "A", 1),
            reported(5, "A", 1),
            review_requested(6, "A", 1),
            spawned(7, "B", 1),
            reported(8, "B", 1),
        ];
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        let Some(Step::NeedsYou { task, body }) = steps
            .iter()
            .find(|step| matches!(step, Step::NeedsYou { .. }))
        else {
            panic!("a card: {steps:?}");
        };
        assert_eq!(task, "B");
        assert!(body.starts_with(&review_off_prefix("B")), "{body}");
        assert!(!steps.iter().any(|s| matches!(s, Step::SkipReview { .. })));
        let mut told = log;
        told.push(escalated(9, "B", body));
        let steps = plan_for(
            &folded(&told),
            &Facts::default(),
            &config(MergePolicy::Auto, 4),
        );
        assert!(
            !steps
                .iter()
                .any(|s| matches!(s, Step::NeedsYou { .. } | Step::SkipReview { .. })),
            "one card: {steps:?}"
        );
    }

    /// Review on but never started is not review off: nothing passes the task.
    #[test]
    fn a_review_that_is_on_is_never_skipped() {
        let log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
        ];
        let state = folded(&log);
        let steps = plan_with(
            &state,
            &Facts::default(),
            &config(MergePolicy::Auto, 4),
            true,
        );
        assert!(
            !steps
                .iter()
                .any(|step| matches!(step, Step::SkipReview { .. })),
            "{steps:?}"
        );
    }

    /// With review off a repository passes on its gates alone: the skip is
    /// planned once, and once recorded the task is Passed.
    #[test]
    fn review_off_passes_on_the_hand_ins_checks() {
        let mut log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
        ];
        log.push(ev(
            5,
            EventKind::ReviewSkipped {
                task: "A".to_string(),
                attempt: 1,
                settings: String::new(),
            },
        ));
        let state = folded(&log);
        assert_eq!(state.tasks["A"].status, TaskStatus::Passed);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(
            !steps
                .iter()
                .any(|step| matches!(step, Step::SkipReview { .. })),
            "the skip is recorded once: {steps:?}"
        );
    }

    #[test]
    fn a_task_that_is_not_ready_to_land_is_left_alone() {
        // Reported, its review out and undecided: not ready, and not startable
        // either.
        let log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
            review_requested(5, "A", 1),
        ];
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "{steps:?}");
    }

    #[test]
    fn a_finished_run_plans_nothing() {
        let mut log = run_with(&["A"]);
        log.push(ev(
            3,
            EventKind::RunFinished {
                abandoned: Vec::new(),
            },
        ));
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "{steps:?}");
    }

    #[test]
    fn a_run_that_never_started_plans_nothing() {
        let state = RunState::default();
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "{steps:?}");
    }

    #[test]
    fn the_state_after_a_start_plans_no_second_start() {
        let before = folded(&run_with(&["A"]));
        let first = plan_for(&before, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert_eq!(
            first,
            vec![Step::Start {
                task: "A".to_string()
            }]
        );
        // What recording that start leaves behind: the attempt is in the log, so
        // the task is Working rather than Queued.
        let mut log = run_with(&["A"]);
        log.push(spawned(3, "A", 1));
        let after = folded(&log);
        let steps = plan_for(&after, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "A is already started: {steps:?}");
    }

    #[test]
    fn the_state_after_a_landing_plans_no_second_landing() {
        let before = folded(&ready_log("A"));
        let first = plan_for(&before, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(matches!(first.as_slice(), [Step::Land { .. }]), "{first:?}");
        // What recording that landing leaves behind.
        let mut log = ready_log("A");
        log.push(ev(
            7,
            EventKind::TaskLanded {
                task: "A".to_string(),
                base: "main".to_string(),
                head: "A-commit".to_string(),
                number: Some(7),
                outcome: LandOutcome::Merged,
            },
        ));
        let after = folded(&log);
        let steps = plan_for(&after, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "A has landed: {steps:?}");
    }

    /// The chat-tail shape: the review failed on every round, a person
    /// overrode the failure and approved the head.
    fn overridden_approved_log(id: &str) -> Vec<Event> {
        let mut log = two_failed_rounds_log(id);
        log.push(spawned(11, id, 3));
        log.push(reported(12, id, 3));
        log.push(review_requested(13, id, 3));
        log.push(review_failed(14, id, 3, 13));
        log.push(ev(
            15,
            EventKind::TaskPrOpened {
                task: id.to_string(),
                number: 7,
                url: String::from("https://example.invalid/pull/7"),
                head: format!("shprd/r1/{id}"),
            },
        ));
        log.push(Event {
            seq: 16,
            at_ms: 16_000,
            actor: Actor::Human,
            kind: EventKind::Override {
                task: id.to_string(),
                rule: crate::rules::INTEGRATE_AFTER_FAILED_GATE.to_string(),
                reason: String::from("take it as it is"),
                attempt: None,
                gate: None,
            },
        });
        log.push(Event {
            seq: 17,
            at_ms: 17_000,
            actor: Actor::Human,
            kind: EventKind::TaskApproved {
                task: id.to_string(),
                number: 7,
                head_sha: format!("{id}-commit"),
            },
        });
        log
    }

    #[test]
    fn an_overridden_approved_task_lands_once() {
        let mut log = overridden_approved_log("A");
        let state = folded(&log);
        let cfg = config(MergePolicy::Ask, 4);
        let steps = plan_for(&state, &tipped("A", "A-commit"), &cfg);
        assert_eq!(
            steps,
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Ask,
            }]
        );
        log.push(ev(
            20,
            EventKind::TaskLanded {
                task: "A".to_string(),
                base: "main".to_string(),
                head: "A-commit".to_string(),
                number: Some(7),
                outcome: LandOutcome::Merged,
            },
        ));
        let after = folded(&log);
        for policy in [MergePolicy::Ask, MergePolicy::Auto, MergePolicy::Checks] {
            let steps = plan_for(&after, &Facts::default(), &config(policy, 4));
            assert!(steps.is_empty(), "A has landed ({policy:?}): {steps:?}");
        }
    }

    #[test]
    fn an_overridden_failed_review_opens_its_pr_under_checks_and_never_spawns() {
        let mut log = two_failed_rounds_log("A");
        log.push(Event {
            seq: 11,
            at_ms: 11_000,
            actor: Actor::Human,
            kind: EventKind::Override {
                task: "A".to_string(),
                rule: crate::rules::INTEGRATE_AFTER_FAILED_GATE.to_string(),
                reason: String::from("take it as it is"),
                attempt: None,
                gate: None,
            },
        });
        let state = folded(&log);
        let cfg = config(MergePolicy::Checks, 4);
        let mut facts = Facts::default();
        facts.prs.insert("A".to_string(), PrFacts::default());
        let steps = plan_for(&state, &facts, &cfg);
        assert_eq!(
            steps,
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Checks,
            }]
        );
        // The forge unknown, or a worker still idle in its pane: still no spawn.
        for facts in [Facts::default(), {
            let mut f = Facts::default();
            f.live.insert("A".to_string());
            f
        }] {
            let steps = plan_for(&state, &facts, &cfg);
            assert!(
                !steps
                    .iter()
                    .any(|s| matches!(s, Step::SendBack { .. } | Step::Start { .. })),
                "no new attempt after an override: {steps:?}"
            );
        }
    }

    /// A log whose one task handed in and had its review fail on attempt 1.
    fn review_failed_log(id: &str) -> Vec<Event> {
        vec![
            started(1),
            added(2, id, &[]),
            spawned(3, id, 1),
            reported(4, id, 1),
            review_requested(5, id, 1),
            review_failed(6, id, 1, 5),
        ]
    }

    /// The same task on attempt 2, whose review failed as well: two spent
    /// rounds of the default two.
    fn two_failed_rounds_log(id: &str) -> Vec<Event> {
        let mut log = review_failed_log(id);
        log.push(spawned(7, id, 2));
        log.push(reported(8, id, 2));
        log.push(review_requested(9, id, 2));
        log.push(review_failed(10, id, 2, 9));
        log
    }

    #[test]
    fn a_host_that_cannot_be_asked_holds_the_send_back_and_the_start() {
        // A send-back and a start spawn a worker and read liveness: with the
        // host unknown neither is planned, and both come back once it answers.
        let facts = Facts {
            live_unknown: true,
            ..Facts::default()
        };
        let state = folded(&review_failed_log("A"));
        let steps = plan_for(&state, &facts, &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "{steps:?}");
        let queued = folded(&[started(1), added(2, "B", &[])]);
        let steps = plan_for(&queued, &facts, &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "{steps:?}");
        let steps = plan_for(&queued, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(
            matches!(steps.as_slice(), [Step::Start { .. }]),
            "{steps:?}"
        );
    }

    #[test]
    fn a_host_that_cannot_be_asked_holds_the_review_start_until_it_answers() {
        // MA4: a handed-in task is not given a review start while the host
        // cannot be asked (and review on is not read as review off); the first
        // pass the host answers plans it.
        let state = folded(&[
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
        ]);
        let unknown = Facts {
            live_unknown: true,
            ..Facts::default()
        };
        let cfg = config(MergePolicy::Auto, 4);
        let held = plan_with(&state, &unknown, &cfg, true);
        assert!(
            !held.iter().any(|s| matches!(s, Step::Review { .. })),
            "{held:?}"
        );
        let answered = plan_with(&state, &Facts::default(), &cfg, true);
        assert!(
            answered
                .iter()
                .any(|s| matches!(s, Step::Review { task } if task == "A")),
            "{answered:?}"
        );
    }

    /// A log where `A` handed in and the person then reopened it.
    fn reopened_log() -> Vec<Event> {
        let mut log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
        ];
        log.push(Event {
            seq: 5,
            at_ms: 5_000,
            actor: Actor::Human,
            kind: EventKind::TaskReopened {
                task: String::from("A"),
                attempt: 1,
            },
        });
        log
    }

    #[test]
    fn a_reopened_task_with_no_agent_is_started_on_its_worktree() {
        let state = folded(&reopened_log());
        assert_eq!(
            state.tasks.get("A").map(|task| task.status),
            Some(TaskStatus::Queued),
            "a reopen with no agent yet is not Working"
        );
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 1));
        assert_eq!(
            steps,
            vec![Step::Start {
                task: String::from("A")
            }],
            "{steps:?}"
        );
        // A start that failed leaves the task Queued, so the next pass plans
        // the same start again.
        let retry = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 1));
        assert_eq!(retry, steps);
        // Not while the host cannot be asked, and not over a live worker.
        let unknown = Facts {
            live_unknown: true,
            ..Facts::default()
        };
        assert!(plan_for(&state, &unknown, &config(MergePolicy::Auto, 1)).is_empty());
        let live = Facts {
            live: [String::from("A")].into_iter().collect(),
            ..Facts::default()
        };
        assert!(plan_for(&state, &live, &config(MergePolicy::Auto, 1)).is_empty());
    }

    #[test]
    fn a_reopened_task_waits_queued_until_a_slot_frees() {
        let mut log = reopened_log();
        log.push(added(6, "B", &[]));
        log.push(spawned(7, "B", 1));
        let state = folded(&log);
        assert_eq!(
            state.tasks.get("A").map(|task| task.status),
            Some(TaskStatus::Queued)
        );
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 1));
        assert!(steps.is_empty(), "{steps:?}");
        // B hands in: the slot frees and A's agent starts.
        log.push(reported(8, "B", 1));
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 1));
        assert!(
            steps.contains(&Step::Start {
                task: String::from("A")
            }),
            "{steps:?}"
        );
        // A spawn then makes it Working on a new attempt.
        log.push(spawned(9, "A", 2));
        let state = folded(&log);
        assert_eq!(
            state.tasks.get("A").map(|task| task.status),
            Some(TaskStatus::Working)
        );
    }

    #[test]
    fn a_failed_review_with_rounds_left_is_sent_back_by_itself() {
        // The bug the M9 gate found: the review failed with a round left and
        // the pass planned nothing, so the run went quiet on a row nobody could
        // act on.
        let state = folded(&review_failed_log("A"));
        assert_eq!(
            state.tasks.get("A").map(|task| task.status),
            Some(TaskStatus::Failed)
        );
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert_eq!(
            steps,
            vec![Step::SendBack {
                task: String::from("A"),
                attempt: 1,
            }],
            "{steps:?}"
        );
    }

    #[test]
    fn a_stop_after_the_hand_in_does_not_hide_a_failed_review() {
        // The stop rule is about an attempt stopped before it handed in. A tab
        // closed after the hand-in must not leave the failed review with no
        // send-back and no card (audit C12).
        let log = {
            let mut log = review_failed_log("A");
            let task_stopped = EventKind::TaskStopped {
                task: String::from("A"),
                attempt: 1,
            };
            let seq = log.len() as u64 + 1;
            log.push(Event {
                seq,
                at_ms: seq * 1_000,
                actor: Actor::Human,
                kind: task_stopped,
            });
            log
        };
        let state = folded(&log);
        assert_eq!(
            state.tasks.get("A").map(|task| task.status),
            Some(TaskStatus::Failed)
        );
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(
            !steps.is_empty(),
            "the failed review is acted on: {steps:?}"
        );
    }

    /// `A` with `rounds` failed reviews, each with a finding of its own.
    fn distinct_failed_rounds_log(rounds: u32) -> Vec<Event> {
        let mut log = vec![started(1), added(2, "A", &[])];
        let mut seq = 3;
        for attempt in 1..=rounds {
            log.push(spawned(seq, "A", attempt));
            log.push(reported(seq + 1, "A", attempt));
            log.push(review_requested(seq + 2, "A", attempt));
            log.push(review_failed_with(
                seq + 3,
                "A",
                attempt,
                seq + 2,
                &format!("finding number {attempt}"),
            ));
            seq += 4;
        }
        log
    }

    #[test]
    fn four_failed_rounds_with_new_findings_send_back_and_raise_no_card() {
        let state = folded(&distinct_failed_rounds_log(4));
        assert_eq!(crate::gate::failed_review_rounds(&state.tasks["A"]), 4);
        let mut cfg = config(MergePolicy::Auto, 4);
        cfg.review.rounds = 6;
        let steps = plan_for(&state, &Facts::default(), &cfg);
        assert_eq!(
            steps,
            vec![Step::SendBack {
                task: String::from("A"),
                attempt: 4,
            }],
            "{steps:?}"
        );
    }

    #[test]
    fn reaching_the_round_count_stalls_the_task_for_the_coordinator() {
        let state = folded(&distinct_failed_rounds_log(6));
        let mut cfg = config(MergePolicy::Auto, 4);
        cfg.review.rounds = 6;
        let steps = plan_for(&state, &Facts::default(), &cfg);
        assert!(
            matches!(steps.as_slice(), [Step::Escalate { task, .. }] if task == "A"),
            "{steps:?}"
        );
    }

    #[test]
    fn a_finding_that_comes_back_stalls_before_the_round_count() {
        // Two rounds, same finding, six allowed: the coordinator is told.
        let state = folded(&two_failed_rounds_log("A"));
        let mut cfg = config(MergePolicy::Auto, 4);
        cfg.review.rounds = 6;
        let steps = plan_for(&state, &Facts::default(), &cfg);
        assert!(
            matches!(steps.as_slice(), [Step::Escalate { task, .. }] if task == "A"),
            "{steps:?}"
        );
    }

    #[test]
    fn a_stall_answered_with_another_round_goes_back() {
        let mut log = two_failed_rounds_log("A");
        log.push(ev(
            11,
            EventKind::AskRaised {
                task: String::from("A"),
                ask: gate::rounds_spent_ask(2),
                ask_kind: crate::ask::AskKind::Question,
                text: String::from("stalled"),
                options: Vec::new(),
                created_at_ms: 11_000,
                expires_at_ms: None,
            },
        ));
        log.push(ev(
            12,
            EventKind::AskAnswered {
                task: String::from("A"),
                ask: gate::rounds_spent_ask(2),
                answer: String::from("retry with another round"),
            },
        ));
        let state = folded(&log);
        let mut cfg = config(MergePolicy::Auto, 4);
        cfg.review.rounds = 6;
        let steps = plan_for(&state, &Facts::default(), &cfg);
        assert!(
            matches!(steps.as_slice(), [Step::SendBack { attempt: 2, .. }]),
            "{steps:?}"
        );
    }

    #[test]
    fn a_failed_review_with_no_rounds_left_escalates_instead() {
        let state = folded(&two_failed_rounds_log("A"));
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert_eq!(steps.len(), 1, "never both: {steps:?}");
        let Step::Escalate {
            task,
            body,
            default_action,
            ..
        } = &steps[0]
        else {
            panic!("a task out of rounds asks a person: {steps:?}");
        };
        assert_eq!(task, "A");
        assert!(
            body.starts_with(&gate::rounds_spent_prefix("A", 2, 2)),
            "{body}"
        );
        assert!(
            body.contains("the A retry loses work"),
            "it says what failed: {body}"
        );
        assert!(body.contains("retry with another round"), "{body}");
        assert_eq!(default_action, gate::ESCALATION_ACTION);
    }

    #[test]
    fn one_failed_review_is_never_both_and_never_twice() {
        // One failure, two passes over it: the same single step, and never a
        // send-back beside an escalation.
        let state = folded(&review_failed_log("A"));
        let first = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        let second = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert_eq!(first, second);
        assert_eq!(first.len(), 1, "{first:?}");
        assert!(matches!(first[0], Step::SendBack { .. }), "{first:?}");
    }

    #[test]
    fn the_attempt_after_a_send_back_plans_no_second_one() {
        // What recording the send-back leaves behind: attempt 2 is the newest,
        // so the failure on attempt 1 has been answered.
        let mut log = review_failed_log("A");
        log.push(spawned(7, "A", 2));
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "A was sent back once: {steps:?}");
    }

    #[test]
    fn a_recorded_card_is_not_planned_again() {
        // The verdict decision may already have recorded the card, so the step
        // is planned until the card can be answered; once it is, nothing is.
        let log = two_failed_rounds_log("A");
        let state = folded(&log);
        let first = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        let Step::Escalate { body, .. } = &first[0] else {
            panic!("a card: {first:?}");
        };
        let mut asked = log;
        asked.push(escalated(11, "A", body));
        let state = folded(&asked);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(
            matches!(steps.as_slice(), [Step::Escalate { .. }]),
            "the card still needs its answer route: {steps:?}"
        );

        let mut answered = asked;
        answered.push(ev(
            12,
            EventKind::AskRaised {
                task: String::from("A"),
                ask: gate::rounds_spent_ask(2),
                ask_kind: crate::ask::AskKind::Question,
                text: String::from("out of rounds"),
                options: Vec::new(),
                created_at_ms: 12_000,
                expires_at_ms: None,
            },
        ));
        let state = folded(&answered);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "the card was said once: {steps:?}");
    }

    #[test]
    fn a_failed_review_is_sent_back_while_the_old_agent_is_still_listed_live() {
        // Audit MC3: the worker idle after its hand-in stays live, and the
        // send-back must not wait for it. Phase NeedsYou, rounds left.
        let state = folded(&review_failed_log("A"));
        let mut facts = Facts::default();
        facts.live.insert(String::from("A"));
        let steps = plan_for(&state, &facts, &config(MergePolicy::Auto, 4));
        assert_eq!(
            steps,
            vec![Step::SendBack {
                task: String::from("A"),
                attempt: 1,
            }],
            "{steps:?}"
        );
    }

    #[test]
    fn a_send_back_takes_one_of_the_running_slots() {
        // Two tasks whose reviews failed, one slot: one goes back now and the
        // other waits for a slot, so a pass can never exceed the cap.
        let mut log = review_failed_log("A");
        log.push(added(7, "B", &[]));
        log.push(spawned(8, "B", 1));
        log.push(reported(9, "B", 1));
        log.push(review_requested(10, "B", 1));
        log.push(review_failed(11, "B", 1, 10));
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 1));
        assert_eq!(
            steps,
            vec![Step::SendBack {
                task: String::from("A"),
                attempt: 1,
            }],
            "{steps:?}"
        );
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 2));
        assert_eq!(steps.len(), 2, "a second slot frees B: {steps:?}");
    }

    #[test]
    fn a_failed_review_waiting_for_a_slot_is_going_back_and_starts_when_one_frees() {
        // Two failed reviews, one slot: A goes back now; B waits and is "going
        // back" (nobody's to act on) until A's spawn frees nothing and A hands
        // in again. B is never escalated while it waits.
        let mut log = review_failed_log("A");
        log.push(added(7, "B", &[]));
        log.push(spawned(8, "B", 1));
        log.push(reported(9, "B", 1));
        log.push(review_requested(10, "B", 1));
        log.push(review_failed(11, "B", 1, 10));
        let state = folded(&log);
        let cfg = config(MergePolicy::Auto, 1);
        assert!(super::going_back(
            &state,
            &state.tasks["B"],
            cfg.review.rounds,
            cfg.review.must_fix
        ));
        let steps = plan_for(&state, &Facts::default(), &cfg);
        assert!(
            steps.iter().all(|s| !matches!(s, Step::Escalate { .. })),
            "{steps:?}"
        );
        assert_eq!(steps.len(), 1, "only A takes the one slot: {steps:?}");
        // A slot frees (the cap grows): B goes back by itself.
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 2));
        assert!(
            steps.contains(&Step::SendBack {
                task: String::from("B"),
                attempt: 1
            }),
            "{steps:?}"
        );
    }

    #[test]
    fn a_failed_review_with_its_rounds_spent_is_not_going_back() {
        let state = folded(&review_failed_log("A"));
        assert!(!super::going_back(
            &state,
            &state.tasks["A"],
            0,
            crate::event::Severity::Major
        ));
    }

    #[test]
    fn a_send_back_that_did_not_start_is_a_persons_card() {
        let mut log = review_failed_log("A");
        log.push(escalated(
            7,
            "A",
            &format!("{}no workspace", gate::send_back_failure_prefix("A", 1)),
        ));
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "the card was said once: {steps:?}");
    }

    #[test]
    fn a_landing_that_clashed_is_sent_back_without_spending_a_review_round() {
        // A landing that conflicted records a failed `integrate` gate. The
        // review passed, so no round is spent: the task goes back at once.
        let mut log = ready_log("A");
        log.push(ev(
            7,
            EventKind::GateFailed {
                task: String::from("A"),
                attempt: 1,
                gate: String::from("integrate"),
                findings: vec![crate::event::Finding {
                    severity: crate::event::Severity::Major,
                    title: String::from("clashed with work that landed after it"),
                    location: None,
                    detail: String::new(),
                }],
                source: None,
            },
        ));
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert_eq!(
            steps,
            vec![Step::SendBack {
                task: String::from("A"),
                attempt: 1
            }]
        );
        assert_eq!(crate::gate::failed_review_rounds(&state.tasks["A"]), 0);
        // Said once: the attempt it started is the next pass's newest.
    }

    fn landing_failed(seq: u64, id: &str, attempt: u32, gate: &str) -> Event {
        ev(
            seq,
            EventKind::GateFailed {
                task: id.to_string(),
                attempt,
                gate: gate.to_string(),
                findings: vec![crate::event::Finding {
                    severity: crate::event::Severity::Major,
                    title: String::from("the landing failed"),
                    location: None,
                    detail: String::new(),
                }],
                source: None,
            },
        )
    }

    #[test]
    fn landing_send_backs_are_capped_and_then_ask_a_person() {
        // Two failed landings spend the default two rounds: the third is a
        // card, not another worker and reviewer run.
        let mut log = ready_log("A");
        log.push(landing_failed(7, "A", 1, "ci"));
        log.push(spawned(8, "A", 2));
        log.push(reported(9, "A", 2));
        log.push(landing_failed(10, "A", 2, "integrate"));
        let state = folded(&log);
        assert_eq!(crate::gate::failed_landing_rounds(&state.tasks["A"]), 2);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(
            matches!(steps.as_slice(), [Step::Escalate { task, body, .. }] if task == "A" && body.contains("the landing failed")),
            "{steps:?}"
        );
    }

    #[test]
    fn a_landing_failure_after_a_rounds_card_gets_its_own_card() {
        // NC3: attempt 2 already has its `review-out-2` card; its landing then
        // fails with the landing rounds spent. The card of the landing is a
        // separate one, planned with its own ask, never swallowed by the review's.
        let mut log = ready_log("A");
        log.push(landing_failed(7, "A", 1, "ci"));
        log.push(spawned(8, "A", 2));
        log.push(reported(9, "A", 2));
        log.push(ev(
            10,
            EventKind::AskRaised {
                task: String::from("A"),
                ask: gate::rounds_spent_ask(2),
                ask_kind: crate::ask::AskKind::Question,
                text: String::from("out of rounds"),
                options: Vec::new(),
                created_at_ms: 10_000,
                expires_at_ms: None,
            },
        ));
        log.push(landing_failed(11, "A", 2, "ci"));
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        let [Step::Escalate { ask, body, .. }] = steps.as_slice() else {
            panic!("the landing is put in front of a person: {steps:?}");
        };
        assert_eq!(ask, &gate::landing_spent_ask(2, 2));
        assert!(body.contains("its landing of"), "{body}");
        assert_eq!(gate::card_attempt("A", body), Some(2));
    }

    #[test]
    fn a_clash_card_does_not_offer_taking_it_as_it_is() {
        let mut log = ready_log("A");
        log.push(landing_failed(7, "A", 1, "ci"));
        log.push(spawned(8, "A", 2));
        log.push(reported(9, "A", 2));
        log.push(landing_failed(10, "A", 2, "integrate"));
        let state = folded(&log);
        let task = &state.tasks["A"];
        assert_eq!(
            gate::spent_options(task),
            vec!["retry with another round", "drop it"]
        );
        assert!(
            gate::rounds_spent_followup(task, "review-out-2-landing-2", "take it as it is")
                .is_none()
        );
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        let [Step::Escalate { body, .. }] = steps.as_slice() else {
            panic!("{steps:?}");
        };
        assert!(!body.contains("take it as it is"), "{body}");
    }

    /// The task taken as it is on attempt 1, whose landing then clashed, and
    /// redone as attempt 2 that has handed in.
    fn taken_as_is_then_clashed_and_redone(id: &str) -> Vec<Event> {
        let mut log = review_failed_log(id);
        log.push(Event {
            seq: 7,
            at_ms: 7_000,
            actor: Actor::Human,
            kind: EventKind::Override {
                task: id.to_string(),
                rule: crate::rules::INTEGRATE_AFTER_FAILED_GATE.to_string(),
                reason: String::from("take it as it is"),
                attempt: None,
                gate: None,
            },
        });
        log.push(landing_failed(
            8,
            id,
            1,
            crate::rules::LANDING_CONFLICT_GATE,
        ));
        log.push(spawned(9, id, 2));
        log.push(reported(10, id, 2));
        log
    }

    #[test]
    fn a_redo_of_a_taken_as_is_clash_inherits_the_decision_and_lands_without_a_card() {
        let mut log = taken_as_is_then_clashed_and_redone("A");
        let state = folded(&log);
        let decision = crate::rules::carried_decision(&state.tasks["A"])
            .unwrap_or_else(|| panic!("the redo may inherit the person's answer"));
        assert_eq!(decision.seq, 7);
        assert_eq!(decision.head, "A-commit");
        // Without the carry-over the redo is reviewed from scratch.
        let steps = plan_with(
            &state,
            &Facts::default(),
            &config(MergePolicy::Checks, 4),
            true,
        );
        assert_eq!(
            steps,
            vec![Step::Review {
                task: String::from("A")
            }]
        );
        // The engine records the carry-over, citing the answer.
        log.push(ev(
            11,
            EventKind::ReviewCarriedOver {
                task: String::from("A"),
                attempt: 2,
                decision_seq: 7,
                accepted_head: String::from("A-commit"),
                head: String::from("A-redo"),
            },
        ));
        let state = folded(&log);
        let task = &state.tasks["A"];
        assert_eq!(task.status, TaskStatus::Passed);
        assert_eq!(task.carried_over.len(), 1);
        assert_eq!(task.carried_over[0].decision_seq, 7);
        crate::rules::may_land(task, "A-redo")
            .unwrap_or_else(|err| panic!("the decision carried over: {err}"));
        assert!(crate::rules::may_land(task, "elsewhere").is_err());
        let cfg = config(MergePolicy::Checks, 4);
        let mut facts = Facts::default();
        facts.prs.insert("A".to_string(), PrFacts::default());
        let steps = plan_with(&state, &facts, &cfg, true);
        assert_eq!(
            steps,
            vec![Step::Land {
                task: String::from("A"),
                policy: MergePolicy::Checks,
            }],
            "no review, no card: it lands once checks pass"
        );
    }

    #[test]
    fn a_redo_after_an_ordinary_review_failure_inherits_nothing() {
        // Attempt 1 was not taken as it is: the review failed and the task went back.
        let mut log = review_failed_log("A");
        log.push(spawned(7, "A", 2));
        log.push(reported(8, "A", 2));
        let state = folded(&log);
        assert_eq!(crate::rules::carried_decision(&state.tasks["A"]), None);
        // A clash with no decision before it inherits nothing either.
        let mut log = ready_log("A");
        log.push(landing_failed(
            7,
            "A",
            1,
            crate::rules::LANDING_CONFLICT_GATE,
        ));
        log.push(spawned(8, "A", 2));
        log.push(reported(9, "A", 2));
        let state = folded(&log);
        assert_eq!(crate::rules::carried_decision(&state.tasks["A"]), None);
    }

    #[test]
    fn a_carried_decision_survives_a_second_clash() {
        let mut log = taken_as_is_then_clashed_and_redone("A");
        log.push(ev(
            11,
            EventKind::ReviewCarriedOver {
                task: String::from("A"),
                attempt: 2,
                decision_seq: 7,
                accepted_head: String::from("A-commit"),
                head: String::from("A-redo"),
            },
        ));
        log.push(landing_failed(
            12,
            "A",
            2,
            crate::rules::LANDING_CONFLICT_GATE,
        ));
        log.push(spawned(13, "A", 3));
        log.push(reported(14, "A", 3));
        let state = folded(&log);
        let decision = crate::rules::carried_decision(&state.tasks["A"])
            .unwrap_or_else(|| panic!("the person's answer outlives a second clash"));
        assert_eq!(decision.seq, 7);
        assert_eq!(decision.head, "A-redo");
    }

    #[test]
    fn a_clash_is_redone_even_while_the_finished_worker_is_still_listed_live() {
        // The live bug: a hand-in clashed before its review, and the worker that
        // handed in sat idle in its pane, so it stayed in the live set. The redo
        // waited on it for ever and the task stayed on Needs you.
        let mut log = vec![
            started(1),
            added(2, "A", &[]),
            spawned(3, "A", 1),
            reported(4, "A", 1),
        ];
        log.push(ev(
            5,
            EventKind::GateFailed {
                task: String::from("A"),
                attempt: 1,
                gate: String::from("integrate"),
                findings: Vec::new(),
                source: None,
            },
        ));
        log.push(escalated(
            6,
            "A",
            "A clashed with work that landed after it; it is being redone on top of the latest",
        ));
        let state = folded(&log);
        let mut facts = Facts::default();
        facts.live.insert(String::from("A"));
        let steps = plan_for(&state, &facts, &config(MergePolicy::Auto, 4));
        assert_eq!(
            steps,
            vec![Step::SendBack {
                task: String::from("A"),
                attempt: 1
            }]
        );
    }

    #[test]
    fn a_retry_answer_grants_one_more_round() {
        // The card's first choice is answered through the API: one more round
        // for this task, which the next pass spends by sending it back once.
        let mut log = two_failed_rounds_log("A");
        let ask = gate::rounds_spent_ask(2);
        log.push(ev(
            11,
            EventKind::AskRaised {
                task: String::from("A"),
                ask: ask.clone(),
                ask_kind: crate::ask::AskKind::Question,
                text: String::from("out of rounds"),
                options: Vec::new(),
                created_at_ms: 11_000,
                expires_at_ms: None,
            },
        ));
        log.push(ev(
            12,
            EventKind::AskAnswered {
                task: String::from("A"),
                ask,
                answer: String::from(gate::RETRY_CHOICE),
            },
        ));
        let state = folded(&log);
        assert_eq!(
            gate::granted_rounds(&state, state.tasks.get("A").expect("A")),
            1
        );
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert_eq!(
            steps,
            vec![Step::SendBack {
                task: String::from("A"),
                attempt: 2,
            }],
            "{steps:?}"
        );
    }

    #[test]
    fn an_answer_that_is_not_a_retry_grants_nothing() {
        let mut log = two_failed_rounds_log("A");
        let ask = gate::rounds_spent_ask(2);
        log.push(ev(
            11,
            EventKind::AskRaised {
                task: String::from("A"),
                ask: ask.clone(),
                ask_kind: crate::ask::AskKind::Question,
                text: String::from("out of rounds"),
                options: Vec::new(),
                created_at_ms: 11_000,
                expires_at_ms: None,
            },
        ));
        log.push(ev(
            12,
            EventKind::AskAnswered {
                task: String::from("A"),
                ask,
                answer: String::from("take it as it is"),
            },
        ));
        let state = folded(&log);
        let steps = plan_for(&state, &Facts::default(), &config(MergePolicy::Auto, 4));
        assert!(steps.is_empty(), "the person decided: {steps:?}");
    }

    #[test]
    fn the_same_input_plans_the_same_actions() {
        let state = folded(&run_with(&["A", "B", "C"]));
        let facts = Facts::default();
        let config = config(MergePolicy::Auto, 2);
        let first = plan_for(&state, &facts, &config);
        let second = plan_for(&state, &facts, &config);
        assert_eq!(first, second);
        assert_eq!(first.len(), 2, "the cap holds: {first:?}");
    }

    /// A log where `B` depends on `A` and `A` was dropped.
    fn dropped_dependency_log() -> Vec<Event> {
        vec![
            started(1),
            added(2, "A", &[]),
            added(3, "B", &["A"]),
            ev(
                4,
                EventKind::TaskDropped {
                    task: String::from("A"),
                    reason: String::from("re-landed as another task"),
                },
            ),
        ]
    }

    fn dep_card(seq: u64) -> Event {
        ev(
            seq,
            EventKind::AskRaised {
                task: String::from("B"),
                ask: gate::dep_dropped_ask("A"),
                ask_kind: crate::ask::AskKind::Question,
                text: gate::dep_dropped_body("B", "A"),
                options: Vec::new(),
                created_at_ms: seq * 1000,
                expires_at_ms: None,
            },
        )
    }

    fn dep_answer(seq: u64, answer: &str) -> Event {
        ev(
            seq,
            EventKind::AskAnswered {
                task: String::from("B"),
                ask: gate::dep_dropped_ask("A"),
                answer: answer.to_string(),
            },
        )
    }

    #[test]
    fn a_dropped_dependency_raises_one_card_and_start_anyway_starts_the_dependent() {
        let mut log = dropped_dependency_log();
        let state = folded(&log);
        let cfg = config(MergePolicy::Auto, 4);
        let steps = plan_for(&state, &Facts::default(), &cfg);
        assert_eq!(
            steps,
            vec![Step::DepDropped {
                task: String::from("B"),
                dep: String::from("A"),
                body: gate::dep_dropped_body("B", "A"),
            }]
        );
        // Raised once: with the card in the log the next pass plans nothing.
        log.push(dep_card(5));
        let state = folded(&log);
        assert!(plan_for(&state, &Facts::default(), &cfg).is_empty());
        // `start anyway` releases the dependent, in the plan and in the rules.
        log.push(dep_answer(6, "start anyway"));
        let state = folded(&log);
        assert_eq!(
            plan_for(&state, &Facts::default(), &cfg),
            vec![Step::Start {
                task: String::from("B")
            }]
        );
        let mut with_spawn = log;
        with_spawn.push(spawned(7, "B", 1));
        assert!(RunState::fold(&with_spawn).is_ok());
    }

    #[test]
    fn a_dropped_dependency_still_blocks_a_spawn_until_the_card_is_answered() {
        let mut log = dropped_dependency_log();
        log.push(spawned(5, "B", 1));
        assert!(RunState::fold(&log).is_err());
    }

    #[test]
    fn a_drop_answer_drops_the_dependent() {
        let mut log = dropped_dependency_log();
        log.push(dep_card(5));
        let state = folded(&log);
        let task = state.tasks.get("B").expect("B");
        let kind = gate::rounds_spent_followup(task, &gate::dep_dropped_ask("A"), "drop it");
        assert!(matches!(kind, Some(EventKind::TaskDropped { .. })));
        let none = gate::rounds_spent_followup(task, &gate::dep_dropped_ask("A"), "start anyway");
        assert!(none.is_none());
    }

    // -- NS5 / NC5: checks that never settle get a deadline and a card --

    fn open_pr(checks_since_ms: Option<u64>, none_reported: bool) -> PrFacts {
        PrFacts {
            open: true,
            merged: false,
            checks: None,
            head: Some("A-commit".to_string()),
            number: Some(7),
            checks_since_ms,
            checks_none_reported: none_reported,
            checks_unfinished: if none_reported {
                Vec::new()
            } else {
                vec!["ci".to_string(), "lint".to_string()]
            },
            conflicting: false,
            ..PrFacts::default()
        }
    }

    fn stuck_card_log(n: usize, answer: Option<&str>) -> Vec<Event> {
        stuck_card_log_at("A-commit", n, answer)
    }

    /// [`stuck_card_log`] with the card named after `head`: a card raised for
    /// the commit the task would land.
    fn stuck_card_log_at(head: &str, n: usize, answer: Option<&str>) -> Vec<Event> {
        let ask = gate::checks_stuck_ask(head, n);
        let mut log = ready_log("A");
        log.push(ev(
            7,
            EventKind::AskRaised {
                task: String::from("A"),
                ask: ask.clone(),
                ask_kind: crate::ask::AskKind::Question,
                text: String::from("stuck"),
                options: Vec::new(),
                created_at_ms: 7000,
                expires_at_ms: None,
            },
        ));
        if let Some(answer) = answer {
            log.push(ev(
                8,
                EventKind::AskAnswered {
                    task: String::from("A"),
                    ask,
                    answer: answer.to_string(),
                },
            ));
        }
        log
    }

    #[test]
    fn unfinished_checks_raise_one_card_after_the_deadline_and_not_before() {
        let state = folded(&ready_log("A"));
        let cfg = config(MergePolicy::Checks, 4);
        let mut facts = Facts {
            now_ms: 100_000_000,
            ..Facts::default()
        };
        let young = 100_000_000 - gate::CHECKS_WAIT_MS + 1;
        facts
            .prs
            .insert("A".to_string(), open_pr(Some(young), false));
        assert!(
            plan_for(&state, &facts, &cfg).is_empty(),
            "inside the bound"
        );
        let old = 100_000_000 - gate::CHECKS_WAIT_MS;
        facts.prs.insert("A".to_string(), open_pr(Some(old), false));
        let steps = plan_for(&state, &facts, &cfg);
        match steps.as_slice() {
            [Step::ChecksStuck { task, ask, body }] => {
                assert_eq!(task, "A");
                assert_eq!(ask, &gate::checks_stuck_ask("A-commit", 1));
                assert!(body.contains("ci, lint"), "names the checks: {body}");
            }
            other => panic!("one card: {other:?}"),
        }
        // Said once: an open card plans nothing more.
        let state = folded(&stuck_card_log(1, None));
        assert!(plan_for(&state, &facts, &cfg).is_empty(), "card is open");
    }

    /// A pull request whose only checks were cancelled with no other run.
    fn cancelled_pr(reruns: u32) -> PrFacts {
        PrFacts {
            // Long overdue: only the reruns hold the card back.
            checks_since_ms: Some(0),
            checks_unfinished: vec!["ci".to_string()],
            checks_cancelled: vec!["ci".to_string()],
            checks_reruns: reruns,
            ..open_pr(Some(0), false)
        }
    }

    #[test]
    fn a_cancelled_check_is_rerun_not_carded_until_the_reruns_are_spent() {
        let state = folded(&ready_log("A"));
        let cfg = config(MergePolicy::Checks, 4);
        let mut facts = Facts {
            now_ms: 100_000_000,
            ..Facts::default()
        };
        for spent in 0..gate::MAX_CHECKS_RERUNS {
            facts.prs.insert("A".to_string(), cancelled_pr(spent));
            let steps = plan_for(&state, &facts, &cfg);
            assert!(
                matches!(
                    steps.as_slice(),
                    [Step::RerunChecks { task, number: 7, head, checks, attempt }]
                        if task == "A" && head == "A-commit" && checks == &["ci"]
                            && *attempt == spent + 1
                ),
                "rerun {spent}: {steps:?}"
            );
        }
        facts
            .prs
            .insert("A".to_string(), cancelled_pr(gate::MAX_CHECKS_RERUNS));
        let steps = plan_for(&state, &facts, &cfg);
        assert!(
            matches!(steps.as_slice(), [Step::ChecksStuck { .. }]),
            "spent: the card is raised: {steps:?}"
        );
    }

    #[test]
    fn a_real_failing_check_is_landed_for_its_send_back_and_never_rerun() {
        let state = folded(&ready_log("A"));
        let cfg = config(MergePolicy::Checks, 4);
        let mut facts = Facts {
            now_ms: 100_000_000,
            ..Facts::default()
        };
        facts.prs.insert(
            "A".to_string(),
            PrFacts {
                checks: Some(false),
                checks_since_ms: None,
                checks_unfinished: Vec::new(),
                ..open_pr(None, false)
            },
        );
        let steps = plan_for(&state, &facts, &cfg);
        assert!(
            matches!(steps.as_slice(), [Step::Land { .. }]),
            "the landing records the red check, which sends the task back: {steps:?}"
        );
    }

    #[test]
    fn a_pull_request_with_no_checks_gets_a_card_after_a_short_grace() {
        let state = folded(&ready_log("A"));
        let cfg = config(MergePolicy::Checks, 4);
        let mut facts = Facts {
            now_ms: 100_000_000,
            ..Facts::default()
        };
        facts.prs.insert(
            "A".to_string(),
            open_pr(Some(100_000_000 - gate::NO_CHECKS_GRACE_MS + 1), true),
        );
        assert!(
            plan_for(&state, &facts, &cfg).is_empty(),
            "workflow may not have registered yet"
        );
        facts.prs.insert(
            "A".to_string(),
            open_pr(Some(100_000_000 - gate::NO_CHECKS_GRACE_MS), true),
        );
        let steps = plan_for(&state, &facts, &cfg);
        assert!(
            matches!(steps.as_slice(), [Step::ChecksStuck { body, .. }] if body.contains("no checks")),
            "{steps:?}"
        );
    }

    #[test]
    fn a_conflicting_pull_request_with_no_checks_is_landed_for_its_clash_not_carded() {
        let state = folded(&ready_log("A"));
        let cfg = config(MergePolicy::Checks, 4);
        let mut facts = Facts {
            now_ms: 100_000_000,
            ..Facts::default()
        };
        let mut pr = open_pr(Some(0), true);
        pr.conflicting = true;
        facts.prs.insert("A".to_string(), pr);
        assert_eq!(
            plan_for(&state, &facts, &cfg),
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Checks,
            }],
            "the landing records the clash; no checks-stuck card"
        );
    }

    #[test]
    fn land_anyway_releases_the_wait_and_keep_waiting_allows_a_second_card() {
        let cfg = config(MergePolicy::Checks, 4);
        let mut facts = Facts {
            now_ms: 10_000_000,
            ..Facts::default()
        };
        facts.prs.insert("A".to_string(), open_pr(Some(0), false));
        let state = folded(&stuck_card_log(1, Some("land anyway")));
        assert_eq!(
            plan_for(&state, &facts, &cfg),
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Checks,
            }]
        );
        assert!(gate::checks_land_anyway(
            &state,
            state.tasks.get("A").expect("A")
        ));
        // `keep waiting` is not a release; once the wait runs out again the next
        // card carries the next number.
        let state = folded(&stuck_card_log(1, Some("keep waiting")));
        assert!(!gate::checks_land_anyway(
            &state,
            state.tasks.get("A").expect("A")
        ));
        assert_eq!(gate::checks_kept_waiting(&state, "A", "A-commit"), 1);
        let steps = plan_for(&state, &facts, &cfg);
        assert!(
            matches!(steps.as_slice(), [Step::ChecksStuck { ask, .. }] if *ask == gate::checks_stuck_ask("A-commit", 2)),
            "{steps:?}"
        );
    }

    // -- MS6 / MC1: a pull request at an older head than the tip is landed --

    #[test]
    fn a_pull_request_behind_the_tip_is_landed_so_the_new_commit_is_pushed() {
        // MS6 / MC1: a task re-reviewed at a new commit keeps the pull request
        // its earlier attempt opened. The forge's checks are about a commit the
        // landing would replace, and a landing is the only thing that pushes a
        // task branch, so waiting on that head is a wait with no end.
        let state = folded(&ready_log("A"));
        let cfg = config(MergePolicy::Checks, 4);
        // The tip the pass read is `A-commit`; the pull request is still at the
        // head the attempt before it pushed, with no verdict.
        let mut facts = Facts {
            now_ms: 10_000_000,
            ..tipped("A", "A-commit")
        };
        let mut pr = open_pr(Some(0), false);
        pr.head = Some("0ldhead00000".to_string());
        facts.prs.insert("A".to_string(), pr);
        assert_eq!(
            plan_for(&state, &facts, &cfg),
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Checks,
            }],
            "the landing pushes the tip; nothing waits on the old head"
        );
        // Nor does the row say it waits on those checks.
        assert!(land_wait_reason(&cfg, &state, &facts, state.tasks.get("A").expect("A")).is_none());
        // A pull request at the tip itself still waits: its checks are about
        // the commit that would land.
        let mut same = Facts {
            now_ms: 10_000_000,
            ..tipped("A", "A-commit")
        };
        same.prs.insert("A".to_string(), open_pr(None, false));
        assert!(plan_for(&state, &same, &cfg).is_empty(), "waits at the tip");
    }

    #[test]
    fn the_stuck_checks_card_is_named_after_the_commit_the_landing_pushes() {
        // MC1: a card is only raised for a pull request at the commit that
        // would land, so its id names the tip: `land anyway`, which is compared
        // with that commit, can release it. The wait is overdue here, and the
        // card names the tip.
        let cfg = config(MergePolicy::Checks, 4);
        let state = folded(&ready_log("A"));
        let mut facts = Facts {
            now_ms: 100_000_000,
            ..tipped("A", "A-commit")
        };
        facts.prs.insert(
            "A".to_string(),
            open_pr(Some(100_000_000 - gate::CHECKS_WAIT_MS), false),
        );
        let steps = plan_for(&state, &facts, &cfg);
        assert!(
            matches!(steps.as_slice(), [Step::ChecksStuck { ask, .. }] if *ask == gate::checks_stuck_ask("A-commit", 1)),
            "{steps:?}"
        );
        // With the pull request at another commit, that commit is not what
        // lands, so the pass lands the tip and raises no card at all.
        let mut behind = Facts {
            now_ms: 100_000_000,
            ..tipped("A", "A-commit")
        };
        let mut pr = open_pr(Some(100_000_000 - gate::CHECKS_WAIT_MS), false);
        pr.head = Some("0ldhead00000".to_string());
        behind.prs.insert("A".to_string(), pr);
        assert!(
            matches!(
                plan_for(&state, &behind, &cfg).as_slice(),
                [Step::Land { .. }]
            ),
            "no card for a commit that will not land"
        );
    }

    #[test]
    fn a_card_answering_land_anyway_releases_the_wait_only_when_it_names_the_tip() {
        // MS6: the card is named after the commit the landing pushes, so an
        // answer is compared with that commit. A card named after an older pull
        // request head releases nothing, which is why naming it after the tip
        // is what makes the button work. (The landing itself is planned for a
        // pull request behind the tip, so the wait ends either way; the second
        // half proves the release that the button is for.)
        let cfg = config(MergePolicy::Checks, 4);
        let mut facts = Facts {
            now_ms: 10_000_000,
            ..tipped("A", "A-commit")
        };
        facts.prs.insert("A".to_string(), open_pr(Some(0), false));
        let stale = folded(&stuck_card_log_at("0ldhead00000", 1, Some("land anyway")));
        assert!(!gate::checks_land_anyway(
            &stale,
            stale.tasks.get("A").expect("A")
        ));
        let fresh = folded(&stuck_card_log_at("A-commit", 1, Some("land anyway")));
        assert!(gate::checks_land_anyway(
            &fresh,
            fresh.tasks.get("A").expect("A")
        ));
        assert_eq!(
            plan_for(&fresh, &facts, &cfg),
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Checks,
            }]
        );
    }

    #[test]
    fn a_pull_request_behind_the_reviewed_commit_is_landed_with_no_tip_read() {
        // A tip nobody could read is no reason to wait on a head the landing
        // would replace: the commit the review saw is the one a landing may
        // push, so a pull request at another head is landed too. (A tip that
        // reads past the review is held before this arm, by `held_at_tip`.)
        let state = folded(&ready_log("A"));
        let cfg = config(MergePolicy::Checks, 4);
        let mut facts = Facts {
            now_ms: 10_000_000,
            ..Facts::default()
        };
        let mut pr = open_pr(Some(0), false);
        pr.head = Some("0ldhead00000".to_string());
        facts.prs.insert("A".to_string(), pr);
        assert_eq!(
            plan_for(&state, &facts, &cfg),
            vec![Step::Land {
                task: "A".to_string(),
                policy: MergePolicy::Checks,
            }]
        );
        // With no commit to compare against at all, nothing is concluded.
        assert!(
            land_wait_reason(
                &cfg,
                &state,
                &Facts {
                    now_ms: 10_000_000,
                    ..Facts::default()
                },
                state.tasks.get("A").expect("A")
            )
            .is_none()
        );
    }

    #[test]
    fn a_drop_answer_on_a_stuck_checks_card_drops_the_task() {
        let state = folded(&stuck_card_log(1, None));
        let task = state.tasks.get("A").expect("A");
        let ask = gate::checks_stuck_ask("A-commit", 1);
        assert!(matches!(
            gate::rounds_spent_followup(task, &ask, "drop it"),
            Some(EventKind::TaskDropped { .. })
        ));
        assert!(gate::rounds_spent_followup(task, &ask, "land anyway").is_none());
    }

    #[test]
    fn a_merging_task_waiting_on_checks_says_what_it_waits_for() {
        let state = folded(&ready_log("A"));
        let cfg = config(MergePolicy::Checks, 4);
        let task = state.tasks.get("A").expect("A");
        let mut facts = Facts {
            now_ms: 1_000,
            ..Facts::default()
        };
        facts.prs.insert("A".to_string(), open_pr(Some(0), false));
        let line = land_wait_reason(&cfg, &state, &facts, task).expect("a reason");
        assert!(
            line.contains("ci, lint") && line.contains("a card follows"),
            "{line}"
        );
        facts.prs.get_mut("A").expect("pr").checks = Some(true);
        assert!(land_wait_reason(&cfg, &state, &facts, task).is_none());
    }

    // -- NS14 / S38: an unreadable tip is not "new commits" --

    #[test]
    fn an_unreadable_tip_gets_its_own_card_not_the_new_commits_one() {
        let state = folded(&ready_log("A"));
        let mut facts = Facts::default();
        facts.moved.insert("A".to_string());
        let steps = plan_for(&state, &facts, &config(MergePolicy::Auto, 4));
        assert_eq!(
            steps,
            vec![Step::NeedsYou {
                task: "A".to_string(),
                body: needs_you_body_unreadable("A"),
            }]
        );
        // A tip that read, and is past the review, is the new-commits card.
        facts.tips.insert("A".to_string(), "later".to_string());
        let steps = plan_for(&state, &facts, &config(MergePolicy::Auto, 4));
        assert!(
            matches!(steps.as_slice(), [Step::NeedsYou { body, .. }] if *body != needs_you_body_unreadable("A")),
            "{steps:?}"
        );
    }

    // -- MC4 / MS18 / NC5: the stuck-checks card's edges --

    #[test]
    fn a_drop_on_a_card_naming_a_gone_head_drops_nothing() {
        let state = folded(&stuck_card_log_at("0ldhead00000", 1, None));
        let task = state.tasks.get("A").expect("A");
        let ask = gate::checks_stuck_ask("0ldhead00000", 1);
        assert!(gate::rounds_spent_followup(task, &ask, "drop it").is_none());
    }

    #[test]
    fn a_named_head_with_dashes_is_not_cut_at_the_first_dash() {
        // The log's head is `A-commit`: a card naming `A-other` is a gone head.
        let mut log = stuck_card_log_at("A-commit", 1, None);
        for event in &mut log {
            if let EventKind::ReviewRequested { head, .. } = &mut event.kind {
                *head = Some("A-commit".to_string());
            }
        }
        let state = folded(&log);
        let task = state.tasks.get("A").expect("A");
        assert!(gate::checks_card_names_head(
            task,
            &gate::checks_stuck_ask("A-commit", 1)
        ));
        assert!(!gate::checks_card_names_head(
            task,
            &gate::checks_stuck_ask("A-other", 1)
        ));
    }

    #[test]
    fn keep_waiting_on_no_checks_waits_the_long_bound() {
        let cfg = config(MergePolicy::Checks, 4);
        let state = folded(&stuck_card_log(1, Some("keep waiting")));
        let mut facts = Facts {
            now_ms: 100_000_000,
            ..Facts::default()
        };
        // Past the short grace, inside the long bound: no second card.
        let since = 100_000_000 - gate::NO_CHECKS_GRACE_MS - 1;
        facts
            .prs
            .insert("A".to_string(), open_pr(Some(since), true));
        assert!(plan_for(&state, &facts, &cfg).is_empty());
        let since = 100_000_000 - gate::CHECKS_WAIT_MS;
        facts
            .prs
            .insert("A".to_string(), open_pr(Some(since), true));
        assert!(matches!(
            plan_for(&state, &facts, &cfg).as_slice(),
            [Step::ChecksStuck { .. }]
        ));
    }

    #[test]
    fn a_no_checks_card_closes_when_checks_start() {
        let mut log = stuck_card_log(1, None);
        // Say what the card says: no checks.
        for event in &mut log {
            if let EventKind::AskRaised { text, .. } = &mut event.kind {
                *text = gate::checks_stuck_body("A", &checks_why(&open_pr(Some(0), true)));
            }
        }
        let state = folded(&log);
        let cfg = config(MergePolicy::Checks, 4);
        let mut facts = Facts {
            now_ms: 100_000_000,
            ..Facts::default()
        };
        // Checks are running now: the card about "no checks" is stale.
        facts
            .prs
            .insert("A".to_string(), open_pr(Some(99_000_000), false));
        assert!(matches!(
            plan_for(&state, &facts, &cfg).as_slice(),
            [Step::ChecksStuckClose { ask, .. }] if *ask == gate::checks_stuck_ask("A-commit", 1)
        ));
        // Still none: the card stands.
        facts.prs.insert("A".to_string(), open_pr(Some(0), true));
        assert!(plan_for(&state, &facts, &cfg).is_empty());
    }
}
