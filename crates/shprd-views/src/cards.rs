//! The needs-you card an escalation draws, and whether it still holds.
//!
//! An escalation is a log line: it records what needs deciding at the moment it
//! was raised. What a board draws is that line read against everything the log
//! has recorded since, so a card a person already answered is drawn as the
//! answer left it, and a card about work that has since landed or been dropped
//! is not drawn at all.
//!
//! It is one projector for two readers — `/api/state`'s `needs` list
//! ([`crate::status`]'s caller in the service) and the derived row's reason
//! ([`crate::derived`]) — so the board's card and `shprd status` cannot disagree
//! about whether a person is needed.

use shprd_core::gate;
use shprd_core::state::{Escalation, RunState, TaskStatus};

/// Whether a card asks the person to choose, or only tells them what shprd did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CardKind {
    /// shprd stopped and the person chooses: it needs them.
    #[default]
    Decision,
    /// shprd tells the person something; nothing is left to choose, so it never
    /// makes a task read Needs you.
    Notice,
}

/// The part of a repeated-failure card's body that names the task, step and
/// attempt (up to and including the attempt's closing parenthesis), which is
/// what makes two such cards the same failure; what follows is the error.
fn repeated_failure_family(body: &str) -> Option<&str> {
    let at = body.find(" step has failed the same way ")?;
    let close = body[at..].find("): ")? + at;
    Some(&body[..close])
}

/// The ids a card's actions are drawn from, in the order a client offers them.
pub mod action {
    /// Open the accept dialog for the task.
    pub const REVIEW: &str = "review";
    /// Send the task back to a new attempt (`task.retry`); the task must be failed.
    pub const RETRY: &str = "retry";
    /// Start the task's review again (`task.review_again`); the task must be reported, or passed with its branch moved.
    pub const RETRY_REVIEW: &str = "retry_review";
    /// Open the task again for its worker (`task.reopen`); the task must be reported or passed.
    pub const REOPEN: &str = "reopen";
    /// Deliver the task's brief again (`task.resend_brief`).
    pub const RESEND_BRIEF: &str = "resend_brief";
    /// Open the drop dialog for the task.
    pub const DROP: &str = "drop";
    /// Pass the card's text to the coordinator to sort out.
    pub const ASK_ASSISTANT: &str = "ask_assistant";
    /// Answer an agent's escalation in the chat the card is drawn in.
    pub const REPLY: &str = "reply";
    /// Remove the card (`need.dismiss`).
    pub const DISMISS: &str = "dismiss";
}

/// One button a card offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardAction {
    /// The id, one of [`action`]'s.
    pub id: String,
    /// The words on the button.
    pub label: String,
}

impl CardAction {
    /// The action `id` with its button words.
    fn of(id: &str) -> Self {
        let label = match id {
            action::REVIEW => "Review",
            action::RETRY => "Send back",
            action::RETRY_REVIEW => "Retry review",
            action::REOPEN => "Reopen",
            action::RESEND_BRIEF => "Resend brief",
            action::DROP => "Drop task\u{2026}",
            action::ASK_ASSISTANT => "Ask the assistant",
            action::REPLY => "Reply",
            action::DISMISS => "Dismiss",
            other => {
                debug_assert!(false, "unknown card action id {other}");
                other
            }
        };
        Self {
            id: id.to_string(),
            label: label.to_string(),
        }
    }
}

/// How long a clash notice waits for the redo to start before it asks the person.
pub const CLASH_NOTICE_MS: u64 = 10 * 60 * 1000;

/// One card as a board draws it: what it says, what the person can do about it,
/// and what happens if nobody answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// What needs deciding, as the reader should see it now.
    pub body: String,
    /// The action taken if nobody answers.
    pub default_action: String,
    /// Whether the person chooses, or is only told.
    pub kind: CardKind,
    /// The buttons, first is the primary; never empty.
    pub actions: Vec<CardAction>,
    /// Cards with one key are one question: the newest of a run-wide family, or
    /// the card's own sequence.
    pub key: String,
}

/// What a card says: a land step that keeps failing is already one plain
/// sentence ("Couldn't merge T1: …"), so the engine's marker in front of it
/// (`T1: its `land` step has failed the same way 3 passes in a row (attempt 1): `)
/// is dropped; every other body is read as written.
fn plain_body(body: &str) -> String {
    // A log written before SHPR-83 holds "T1 is ready to land: run `shprd approve T1`": the
    // person in the desktop never types a command, so it reads as the new words do.
    if let Some((head, rest)) = body.split_once(" is ready to land: run `shprd approve ")
        && !head.contains(' ')
        && rest.ends_with('`')
    {
        return format!("{head} is ready to land: Review and Accept it in the Tasks pane");
    }
    // The forge form of the same notice: "... asks: approve pull request #3 on the forge, or run `shprd approve T1`".
    if let Some((head, rest)) = body.split_once(" and its merge policy asks: approve ")
        && let Some((which, tail)) = rest.split_once(" on the forge, or run `shprd approve ")
        && tail.ends_with('`')
    {
        let _ = which;
        return format!("{head} and its merge policy asks: Review and Accept it in the Tasks pane");
    }
    // The words a log written before the Tasks pane became the only place named the forge too.
    if let Some((head, rest)) = body.split_once(
        " and its merge policy asks: Review and Accept it in the Tasks pane, or approve ",
    ) && rest.ends_with(" on the forge")
    {
        return format!("{head} and its merge policy asks: Review and Accept it in the Tasks pane");
    }
    let plain = body
        .split_once(" step has failed the same way ")
        .filter(|(head, _)| head.ends_with("its `land`"))
        .and_then(|(_, rest)| rest.split_once("): "))
        .map(|(_, tail)| tail)
        .filter(|tail| tail.starts_with("Couldn't "));
    plain.unwrap_or(body).to_string()
}

/// The body of the card a spawn records when the brief never reached the agent.
pub const BRIEF_LOST: &str = "brief not delivered";

/// The card `escalation` draws against `state` now, or `None` when it is history.
///
/// It reads the wall clock for the one rule that waits (a clash notice that ages
/// into a decision); [`card_at`] takes the time and is the pure form.
pub fn card(state: &RunState, escalation: &Escalation) -> Option<Card> {
    card_at(state, escalation, wall_ms())
}

/// The wall clock, in ms since the epoch.
pub fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// The card `escalation` draws against `state` at `now_ms`, or `None` when it is
/// history.
///
/// A card is history when nothing is left for the person to decide:
///
/// - its task landed or was dropped, so the work it held back is decided;
/// - a newer attempt answered it, which is how a "retry" a person gave — or a
///   spawn someone ran by hand — retires a card about a failed review, and how
///   an engine card that names no attempt ends once an attempt starts after it;
/// - it offered a spent review's choices and those were answered with a verb
///   the person then ran (see [`answered`]);
///
/// A card about no single task (a run's own) is always kept.
pub fn card_at(state: &RunState, escalation: &Escalation, now_ms: u64) -> Option<Card> {
    card_at_indexed(state, &EscalationIndex::new(state), escalation, now_ms)
}

/// A state's escalations looked up by task, built once per fold.
///
/// [`card_at`] asks, per escalation, about the others of the same task; a caller that draws every card (or every task)
/// builds this once and uses [`card_at_indexed`] so those questions cost a lookup
/// and not a scan of the whole log.
#[derive(Debug, Default)]
pub struct EscalationIndex<'a> {
    /// Each task's escalations, oldest first.
    by_task: std::collections::HashMap<&'a str, Vec<&'a Escalation>>,
}

impl<'a> EscalationIndex<'a> {
    /// Index every escalation in `state` in one pass.
    pub fn new(state: &'a RunState) -> Self {
        let mut index = Self::default();
        for escalation in state.escalations.iter() {
            if let Some(task) = escalation.task.as_deref() {
                index.by_task.entry(task).or_default().push(escalation);
            }
        }
        index
    }

    /// The escalations raised about `task`, in log order.
    pub fn of_task(&self, task: &str) -> &[&'a Escalation] {
        self.by_task.get(task).map_or(&[], Vec::as_slice)
    }
}

/// [`card_at`] with the escalations already indexed (see [`EscalationIndex`]).
pub fn card_at_indexed(
    state: &RunState,
    index: &EscalationIndex<'_>,
    escalation: &Escalation,
    now_ms: u64,
) -> Option<Card> {
    // A person dismissed it: nothing more is asked of them.
    if state.dismissed_needs.contains(&escalation.seq) {
        return None;
    }
    let Some(id) = escalation.task.as_deref() else {
        return Some(run_wide_card(escalation));
    };
    let Some(task) = state.tasks.get(id) else {
        // A card about a task the log no longer holds is the log's to keep: it
        // was raised about something, and dropping it would lose the record.
        return Some(build(
            escalation,
            plain_body(&escalation.body),
            CardKind::Decision,
            &[action::ASK_ASSISTANT, action::DISMISS],
        ));
    };
    // A proposal to close the run is the run's decision, not the task's: it
    // hangs on a landed task exactly when the run's work is done, so the
    // landed-task rule does not retire it.
    let proposes_close = escalation
        .body
        .contains(shprd_core::ask::CLOSE_PROPOSAL_QUESTION);
    if matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped) && !proposes_close {
        return None;
    }
    // A card about an attempt names it, and a newer attempt is the answer to the
    // failure it named.
    let named_attempt = gate::card_attempt(id, &escalation.body);
    if let Some(attempt) = named_attempt
        && task
            .latest_attempt()
            .is_some_and(|latest| latest.n > attempt)
    {
        return None;
    }
    // One failure that repeats is one card: only the newest of a task's
    // `failed the same way` cards for one step and attempt is drawn, so a run
    // of identical failures reads as one card that updates in place rather than
    // one new needs-you card per pass.
    // An unchanged failure is the card already drawn (the earliest with those
    // words), never a new one; a changed error replaces it in place.
    if let Some(family) = repeated_failure_family(&escalation.body) {
        // The family is the step and attempt (the text before the error), so
        // X and Y of an alternating X, Y, X are one family and the last X's
        // immediate predecessor in it is Y. Cards about other things raised in
        // between are not part of the sequence: they never make a repeat look new.
        let family_seq: Vec<&Escalation> = index
            .of_task(id)
            .iter()
            .copied()
            .filter(|other| repeated_failure_family(&other.body) == Some(family))
            .collect();
        // A later card with other words replaces this one.
        let replaced = family_seq
            .iter()
            .any(|other| other.seq > escalation.seq && other.body != escalation.body);
        // Only an identical immediate predecessor is a duplicate: the card
        // already drawn.
        let repeat = family_seq
            .iter()
            .filter(|other| other.seq < escalation.seq)
            .max_by_key(|other| other.seq)
            .is_some_and(|prev| prev.body == escalation.body);
        if replaced || repeat {
            return None;
        }
    }
    // An engine card that names no attempt is about the attempt that was latest when it was
    // raised: an attempt spawned after it (a redo, a send-back) is what it was waiting for.
    // "Ready to land" is about the task's work, not an attempt, and is never retired so.
    if !escalation.by_agent
        && named_attempt.is_none()
        && !is_ready_to_land(&escalation.body)
        && task
            .latest_attempt()
            .and_then(|latest| latest.spawn_seq)
            .is_some_and(|spawned| spawned > escalation.seq)
    {
        return None;
    }
    // An agent's escalation is its opinion when it wrote it. A review that passed after it
    // outranks it: the person is then asked to Accept, not to settle a claim the log has
    // since answered (SHPR-83: a coordinator's false "the worker never asked you" kept a
    // reviewed task at Needs you). The engine's own cards are facts and are never retired so.
    if escalation.by_agent
        && named_attempt.is_none()
        && task.latest_attempt().is_some_and(|latest| {
            latest
                .gates
                .iter()
                .any(|g| g.gate == gate::REVIEW_GATE && g.passed && g.seq > escalation.seq)
        })
    {
        return None;
    }
    // A lost brief is retired by any progress line recorded after it: the agent
    // reported (so it had the brief) or a person's resend recorded one.
    if escalation.body == BRIEF_LOST
        && task
            .last_status
            .as_ref()
            .is_some_and(|progress| progress.seq > escalation.seq)
    {
        return None;
    }
    // A review whose first turn never arrived is retired by the review being started again:
    // the engine records a new request, which the Retry review button asks for.
    // The body may end with what the CLI was waiting on ("...: claude is asking
    // to trust the folder"), so the turn's own words are matched as a prefix.
    if is_review_not_delivered(&escalation.body)
        && task.latest_attempt().is_some_and(|latest| {
            latest
                .reviews
                .iter()
                .any(|request| request.seq > escalation.seq)
        })
    {
        return None;
    }
    if let Some(attempt) = spent_review_attempt(id, &escalation.body)
        && let Some(answer) = gate::rounds_spent_answer(state, task, attempt)
    {
        return answered(task, attempt, escalation, &answer);
    }
    Some(task_card(task, escalation, now_ms))
}

/// Whether `escalation` is an operational card about the run itself: one the
/// engine raised with no task, that the coordinator settles with the verbs it has
/// (a diverged local integration branch, say).
///
/// It reaches the coordinator as news and is not the person's: a client draws it
/// nowhere a person is asked to decide. An agent's own run-wide question is the
/// person's.
pub fn is_operational_run_wide(escalation: &Escalation) -> bool {
    escalation.task.is_none() && !escalation.by_agent
}

/// Whether `body` is the engine's "ready to land" notice.
///
/// The words are the core's own prefix, read from it rather than copied, as
/// `derived.rs` does, so rewording the notice cannot leave this reader behind.
fn is_ready_to_land(body: &str) -> bool {
    body.contains(&shprd_core::tick::needs_you_prefix(""))
}

/// A line naming each failing check of the task's latest attempt that failed no
/// worse on the base, so the card says it is pre-existing and not the worker's.
fn pre_existing_note(task: &shprd_core::state::Task) -> String {
    let Some(report) = task.latest_attempt().and_then(|a| a.report.as_ref()) else {
        return String::new();
    };
    report
        .checks
        .iter()
        .filter_map(|check| {
            check
                .pre_existing
                .as_ref()
                .map(|label| format!("\n`{}` fails: {label}", check.gate))
        })
        .collect()
}

/// Whether `body` says a review's first turn never arrived.
fn is_review_not_delivered(body: &str) -> bool {
    body.starts_with("review kickoff not delivered")
        || body.starts_with("review brief not delivered")
}

/// The id a card with none of its own is keyed by: its sequence.
fn own_key(escalation: &Escalation) -> String {
    format!("need:{}", escalation.seq)
}

/// A card for `escalation` with `body`, `kind` and the `ids` of its buttons.
///
/// Two ids in a row the same (a gated button that fell back to what is already
/// there) are one button.
fn build(escalation: &Escalation, body: String, kind: CardKind, ids: &[&str]) -> Card {
    let mut actions: Vec<CardAction> = Vec::new();
    for id in ids {
        if !actions.iter().any(|have| have.id == *id) {
            actions.push(CardAction::of(id));
        }
    }
    Card {
        body,
        default_action: escalation.default_action.clone(),
        kind,
        actions,
        key: own_key(escalation),
    }
}

/// The card of an escalation with no task: whatever a run says.
fn run_wide_card(escalation: &Escalation) -> Card {
    let ids: &[&str] = if escalation.by_agent {
        &[action::REPLY, action::DISMISS]
    } else {
        &[action::ASK_ASSISTANT, action::DISMISS]
    };
    build(
        escalation,
        plain_body(&escalation.body),
        CardKind::Decision,
        ids,
    )
}

/// `text` with no backtick in it: a card is plain words, never a command.
fn no_backticks(text: &str) -> String {
    text.replace('`', "'")
}

/// The card of an engine or agent escalation about `task`, read against `now_ms`.
fn task_card(task: &shprd_core::state::Task, escalation: &Escalation, now_ms: u64) -> Card {
    let body = &escalation.body;
    let id = task.id.as_str();
    // `Send back` is refused for a task that has not failed, `Retry review` for one that has
    // not reported: the card then offers the assistant in its place.
    let send_back = if task.status == TaskStatus::Failed {
        action::RETRY
    } else {
        action::ASK_ASSISTANT
    };
    let retry_review = if task.status == TaskStatus::Reported {
        action::RETRY_REVIEW
    } else {
        action::ASK_ASSISTANT
    };
    if escalation.by_agent {
        return build(
            escalation,
            plain_body(body),
            CardKind::Decision,
            &[action::REPLY, action::DISMISS],
        );
    }
    let decision = |text: String, ids: &[&str]| build(escalation, text, CardKind::Decision, ids);
    if is_ready_to_land(body) {
        return decision(
            format!("{}{}", plain_body(body), pre_existing_note(task)),
            &[action::REVIEW],
        );
    }
    if body == BRIEF_LOST {
        return decision(plain_body(body), &[action::RESEND_BRIEF, action::DROP]);
    }
    if is_review_not_delivered(body)
        || body.starts_with(&format!("{id}: the engine's review did not start: "))
        || body.starts_with(&format!(
            "{id}: the reviewer's findings could not be read: "
        ))
    {
        return decision(plain_body(body), &[retry_review, action::DROP]);
    }
    // A passed task whose branch moved after its review: its review already wrote
    // its verdict, so Retry review would be refused; the person reopens the task
    // for its worker, or drops it.
    if (*body == shprd_core::tick::needs_you_body_moved(id)
        || *body == shprd_core::tick::needs_you_body_unpinned(id))
        && task.status == TaskStatus::Passed
    {
        return decision(plain_body(body), &[action::REOPEN, action::DROP]);
    }
    // The branch tip could not be read: there is no new commit to review, so no
    // review is offered (it would be refused), only a look and a drop.
    if *body == shprd_core::tick::needs_you_body_unreadable(id) {
        return decision(plain_body(body), &[action::ASK_ASSISTANT, action::DROP]);
    }
    if spent_review_attempt(id, body).is_some() {
        return decision(plain_body(body), &[action::REVIEW, action::DROP]);
    }
    // A hand-off that could not stop the old agent: a worker whose terminal has
    // finished is replaced by a retry, and one still running refuses it.
    if body.starts_with("could not stop ") {
        return decision(plain_body(body), &[action::RETRY, action::DROP]);
    }
    if body.starts_with(&format!("{id}: sending attempt "))
        || body.starts_with(&format!("{id}: sending {id}·a"))
    {
        return decision(plain_body(body), &[send_back, action::DROP]);
    }
    if body.contains(" step has failed the same way ") {
        return decision(plain_body(body), &[action::ASK_ASSISTANT, action::DROP]);
    }
    // A backup that did not start and a provider that gave up share this default.
    if escalation.default_action == "pick the task up by hand" {
        return decision(plain_body(body), &[send_back, action::DROP]);
    }
    if let Some(files) = clash_files(id, body) {
        let line = if files.is_empty() {
            String::new()
        } else {
            format!("\nFiles: {}", no_backticks(&files))
        };
        // The redo is shprd's own: a notice, until it has had time to start and has not.
        if now_ms.saturating_sub(task.touched_at_ms) < CLASH_NOTICE_MS {
            return build(
                escalation,
                format!("{}{line}", clash_notice_words(id)),
                CardKind::Notice,
                &[action::DISMISS],
            );
        }
        return decision(
            format!("{}{line}", clash_stalled_words(id)),
            &[send_back, action::DROP],
        );
    }
    decision(plain_body(body), &[action::ASK_ASSISTANT, action::DISMISS])
}

/// What a clash notice says: the cause, and that shprd is already putting it right.
pub fn clash_notice_words(task: &str) -> String {
    format!(
        "{task} clashed with work that landed after it. shprd is redoing it on top of the latest. Nothing for you to do."
    )
}

/// What a clash says once the redo has not started in time.
pub fn clash_stalled_words(task: &str) -> String {
    format!("{task} clashed with work that landed after it, and the redo has not started.")
}

/// The files `body` says clashed, when it is the card of a landing that clashed.
///
/// An empty list is a clash that named none. The body is written by the landing
/// ("T clashed with work that landed after it; it is being redone …
/// (files in conflict: a, b)") and by older logs in the same words.
fn clash_files(task: &str, body: &str) -> Option<String> {
    let rest = body.strip_prefix(task)?;
    rest.strip_prefix(" clashed with work that landed after it")?;
    let files = body
        .rsplit_once(" (files in conflict: ")
        .and_then(|(_, tail)| tail.strip_suffix(')'))
        .unwrap_or_default();
    Some(files.to_string())
}

/// The attempt a spent review's card names, when `body` is one of those.
///
/// A send-back that did not start is a card too, but it offers no choices and
/// has no ask behind it, so the answer rule never applies to it.
fn spent_review_attempt(task: &str, body: &str) -> Option<u32> {
    let attempt = gate::card_attempt(task, body)?;
    let old = format!("{task}: its review of attempt {attempt} failed ");
    let new = format!(
        "{task}: its review of {} failed ",
        shprd_core::event::attempt_label(task, attempt)
    );
    (body.starts_with(&old) || body.starts_with(&new)).then_some(attempt)
}

/// What an answered spent-review card draws now, or `None` once its verb ran.
///
/// The ask that offered the choices has been consumed by the answer, so a card
/// that kept pointing at it would draw buttons every click of which is refused.
/// Two answers leave the engine's own work:
///
/// - "retry with another round" is a round the engine spends by itself, so the
///   card stands down at once and the new attempt takes over;
/// - any other answer is a decision the run records and the person carries out
///   with a verb of their own, so the card keeps needing them — with the verb
///   named — until that verb's record is in the log.
fn answered(
    task: &shprd_core::state::Task,
    attempt: u32,
    escalation: &Escalation,
    answer: &str,
) -> Option<Card> {
    if !gate::answer_leaves_a_verb(answer) {
        return None;
    }
    // The verb the card names is already in the log, so there is nothing left
    // for the person to do: dropping it is the task's `Dropped` status (read
    // above) and taking it as it is is the override.
    if gate::rounds_spent_verb_ran(task, answer) {
        return None;
    }
    let send_back = if task.status == TaskStatus::Failed {
        action::RETRY
    } else {
        action::ASK_ASSISTANT
    };
    Some(build(
        escalation,
        gate::answered_rounds_body(task, attempt, gate::failed_review_rounds(task), answer),
        CardKind::Decision,
        &[send_back, action::REVIEW, action::DROP],
    ))
}

#[cfg(test)]
mod tests {

    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use shprd_core::ask::AskKind;
    use shprd_core::event::{Finding, Severity};
    use shprd_core::gate;
    use shprd_core::state::{
        AskAnswerRecord, AskRecord, Attempt, Escalation, GateResult, RunState, Task, TaskStatus,
    };

    #[test]
    fn a_repeated_land_failure_card_reads_as_the_plain_sentence() {
        let marked = "T1: its `land` step has failed the same way 3 passes in a row (attempt 1): Couldn't merge T1: this repository has no GitHub remote";
        assert_eq!(
            super::plain_body(marked),
            "Couldn't merge T1: this repository has no GitHub remote"
        );
        let other = "T1: its `start` step has failed the same way 3 passes in a row (attempt 1): no workspace";
        assert_eq!(super::plain_body(other), other);
    }
    use super::card;

    /// One attempt that recorded a failed review gate.
    fn attempt(n: u32) -> Attempt {
        Attempt {
            n,
            agent: String::from("w1"),
            model: None,
            worktree: String::from("/wt/T1"),
            branch: String::from("shprd/r1/T1"),
            spawn_seq: Some(1),
            stopped: false,
            reopened: false,
            clash_fix: None,
            report: None,
            gates: vec![GateResult {
                gate: String::from(gate::REVIEW_GATE),
                passed: false,
                findings: vec![Finding {
                    severity: Severity::Major,
                    title: String::from("No evidence that test_calc.py still passes"),
                    location: None,
                    detail: String::new(),
                }],
                source: None,
                seq: 4,
            }],
            reviews: Vec::new(),
        }
    }

    /// A task holding `attempts`, in the given status.
    fn task(status: TaskStatus, attempts: Vec<Attempt>) -> Task {
        Task {
            id: String::from("T1"),
            title: String::from("a task"),
            scope: Vec::new(),
            acceptance: Vec::new(),
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
            status,
            attempts,
            overrides: Vec::new(),
            carried_over: Vec::new(),
            dropped_reason: None,
            pr: None,
            approved_head: None,
            last_status: None,
            nothing_to_merge: None,
            held: false,
            mode: shprd_core::event::TaskMode::Code,
            findings: None,
            fallbacks: Vec::new(),
            added_at_ms: 0,
            touched_at_ms: 0,
        }
    }

    /// A run holding `T1` and its spent-review card, as the failure leaves it.
    fn spent_run(answer: Option<&str>) -> (RunState, Escalation) {
        let body = gate::rounds_spent_body(&task(TaskStatus::Failed, vec![attempt(1)]), 1, 2, 2);
        let mut state = RunState::default();
        state.tasks.insert(
            String::from("T1"),
            task(TaskStatus::Failed, vec![attempt(1)]).into(),
        );
        std::sync::Arc::make_mut(&mut state.asks).insert(
            (String::from("T1"), gate::rounds_spent_ask(1)),
            AskRecord {
                id: gate::rounds_spent_ask(1),
                task: String::from("T1"),
                kind: AskKind::Question,
                text: body.clone(),
                options: gate::ROUNDS_SPENT_OPTIONS
                    .iter()
                    .map(|choice| (*choice).to_string())
                    .collect(),
                created_at_ms: 1,
                expires_at_ms: None,
                raised_seq: 3,
                answer: answer.map(|text| AskAnswerRecord {
                    text: text.to_string(),
                    seq: 5,
                }),
            },
        );
        let escalation = Escalation {
            task: Some(String::from("T1")),
            body,
            default_action: String::from(gate::ESCALATION_ACTION),
            seq: 4,
            by_agent: false,
            at_ms: 0,
        };
        std::sync::Arc::make_mut(&mut state.escalations).push(escalation.clone());
        (state, escalation)
    }

    #[test]
    fn an_agents_claim_is_retired_by_a_review_that_passed_after_it_but_the_engines_card_is_not() {
        // SHPR-83: a coordinator wrote "T1's worker never asked you" before the review passed.
        let mut at = attempt(1);
        at.gates.push(shprd_core::state::GateResult {
            gate: gate::REVIEW_GATE.to_string(),
            passed: true,
            findings: Vec::new(),
            source: None,
            seq: 9,
        });
        let mut state = RunState::default();
        state.tasks.insert(
            String::from("T1"),
            task(TaskStatus::Passed, vec![at]).into(),
        );
        let claim = |by_agent, seq| Escalation {
            task: Some(String::from("T1")),
            body: String::from("T1's worker never asked you about divide-by-zero"),
            default_action: String::from("wait"),
            seq,
            by_agent,
            at_ms: 0,
        };
        assert!(
            card(&state, &claim(true, 4)).is_none(),
            "the review outranks the opinion"
        );
        assert!(
            card(&state, &claim(true, 12)).is_some(),
            "a claim after the review is still the person's"
        );
        assert!(
            card(&state, &claim(false, 4)).is_some(),
            "an engine card is a fact"
        );
    }

    #[test]
    fn a_reviewer_crash_card_is_gone_once_the_restarted_review_passes() {
        // SHP-87: the crash card names attempt 1, the review restarted and passed.
        use shprd_core::event::{Actor, CheckReport, Event, EventKind, ReportStatus};
        let at = |seq, kind| Event {
            seq,
            at_ms: seq * 1000,
            actor: Actor::Engine,
            kind,
        };
        let events = vec![
            at(
                1,
                EventKind::RunStarted {
                    run_id: "r1".into(),
                    repo: "/repo".into(),
                    base_branch: "main".into(),
                    integration_branch: "integration/m1".into(),
                },
            ),
            at(
                2,
                EventKind::TaskAdded {
                    task: "T1".into(),
                    title: "a task".into(),
                    scope: Vec::new(),
                    acceptance: vec!["it works".into()],
                    tags: Vec::new(),
                    skills: Vec::new(),
                    deps: Vec::new(),
                },
            ),
            at(
                3,
                EventKind::Spawned {
                    task: "T1".into(),
                    attempt: 1,
                    agent: "claude".into(),
                    model: None,
                    worktree: "/wt".into(),
                    branch: "b".into(),
                },
            ),
            at(
                4,
                EventKind::Reported {
                    task: "T1".into(),
                    attempt: 1,
                    status: ReportStatus::Completed,
                    summary: "done".into(),
                    tests: Vec::new(),
                    checks: vec![CheckReport {
                        gate: "tests".into(),
                        command: "cargo test".into(),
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
            at(
                5,
                EventKind::Escalated {
                    task: Some("T1".into()),
                    body: format!(
                        "{}T1 attempt 1 (tab t1), retry? Last output:\nboom",
                        shprd_core::review::REVIEWER_CRASH_PREFIX
                    ),
                    default_action: "wait for the person".into(),
                },
            ),
            at(
                6,
                EventKind::ReviewRequested {
                    task: "T1".into(),
                    attempt: 1,
                    reviewer: "codex".into(),
                    degraded: false,
                    note: None,
                    head: None,
                },
            ),
        ];
        let crash_card = |events: &[Event]| {
            let state = RunState::fold(events).expect("folds");
            let crash = state.escalations.first().expect("the crash escalation");
            super::card_at(&state, crash, 0)
        };
        assert!(crash_card(&events).is_some(), "still open while reviewing");
        let mut passed = events;
        passed.push(at(
            7,
            EventKind::GatePassed {
                task: "T1".into(),
                attempt: 1,
                gate: gate::REVIEW_GATE.into(),
                findings: Vec::new(),
                source: None,
            },
        ));
        assert!(crash_card(&passed).is_none(), "a passing review retires it");
    }

    #[test]
    fn a_review_kickoff_card_is_retired_by_the_review_starting_again() {
        // SHPR-83: "review kickoff not delivered" kept T1 at Needs you even after the review
        // was started again and passed, so its Accept never showed.
        let mut at = attempt(1);
        at.reviews.push(shprd_core::state::ReviewRequest {
            reviewer: "claude".into(),
            degraded: false,
            note: None,
            head: None,
            seq: 3,
            at_ms: 0,
        });
        let mut state = RunState::default();
        state.tasks.insert(
            String::from("T1"),
            task(TaskStatus::Reported, vec![at]).into(),
        );
        let card_at = |seq| Escalation {
            task: Some(String::from("T1")),
            body: String::from("review kickoff not delivered"),
            default_action: String::from("press Retry review"),
            seq,
            by_agent: false,
            at_ms: 0,
        };
        // SHPR-86: the body may say what the CLI was waiting on; it retires the same way.
        let named_at = |seq| Escalation {
            body: String::from(
                "review kickoff not delivered: claude is asking to trust the folder",
            ),
            ..card_at(seq)
        };
        assert!(card(&state, &named_at(4)).is_some());
        assert!(card(&state, &named_at(2)).is_none());
        assert!(
            card(&state, &card_at(4)).is_some(),
            "no newer review request: it stands"
        );
        assert!(
            card(&state, &card_at(2)).is_none(),
            "a review started after it retires it"
        );
    }

    #[test]
    fn a_passed_task_whose_branch_moved_offers_a_review_that_can_run() {
        // SHP-118: the card offered no review button; the news told the person to
        // review a Passed task, which was refused. A review of a passed task is
        // now allowed, and the card lists it.
        let mut state = RunState::default();
        state.tasks.insert(
            String::from("T1"),
            task(TaskStatus::Passed, vec![attempt(1)]).into(),
        );
        for body in [
            shprd_core::tick::needs_you_body_moved("T1"),
            shprd_core::tick::needs_you_body_unpinned("T1"),
        ] {
            let escalation = Escalation {
                task: Some(String::from("T1")),
                body,
                default_action: String::from("wait for a human"),
                seq: 9,
                by_agent: false,
                at_ms: 0,
            };
            let drawn = card(&state, &escalation).expect("the card stands");
            let ids: Vec<&str> = drawn.actions.iter().map(|a| a.id.as_str()).collect();
            assert_eq!(ids, [super::action::REOPEN, super::action::DROP]);
            assert!(!ids.contains(&super::action::RETRY_REVIEW), "{ids:?}");
        }
    }

    #[test]
    fn an_unreadable_tip_offers_no_review_it_would_refuse() {
        // NS14: the card said "new commits" with a review button the server then
        // refused. An unreadable tip has its own card, with no review on it.
        let mut state = RunState::default();
        state.tasks.insert(
            String::from("T1"),
            task(TaskStatus::Passed, vec![attempt(1)]).into(),
        );
        let escalation = Escalation {
            task: Some(String::from("T1")),
            body: shprd_core::tick::needs_you_body_unreadable("T1"),
            default_action: String::from("wait for a human"),
            seq: 9,
            by_agent: false,
            at_ms: 0,
        };
        let drawn = card(&state, &escalation).expect("the card stands");
        let ids: Vec<&str> = drawn.actions.iter().map(|a| a.id.as_str()).collect();
        assert!(!ids.contains(&super::action::RETRY_REVIEW), "{ids:?}");
        assert!(ids.contains(&super::action::DROP), "{ids:?}");
    }

    #[test]
    fn another_escalation_of_a_passed_task_is_not_offered_a_review() {
        let mut state = RunState::default();
        state.tasks.insert(
            String::from("T1"),
            task(TaskStatus::Passed, vec![attempt(1)]).into(),
        );
        let escalation = Escalation {
            task: Some(String::from("T1")),
            body: String::from("T1: the engine's review did not start: no reviewer"),
            default_action: String::from("wait for a human"),
            seq: 9,
            by_agent: false,
            at_ms: 0,
        };
        let drawn = card(&state, &escalation).expect("the card stands");
        assert!(
            drawn
                .actions
                .iter()
                .all(|a| a.id != super::action::RETRY_REVIEW)
        );
    }

    #[test]
    fn old_logs_with_the_command_wording_read_as_the_desktop_words() {
        assert_eq!(
            super::plain_body("T1 is ready to land: run `shprd approve T1`"),
            "T1 is ready to land: Review and Accept it in the Tasks pane"
        );
        assert_eq!(
            super::plain_body(
                "T1 is ready to land and its merge policy asks: approve pull request #3 on the forge, or run `shprd approve T1`"
            ),
            "T1 is ready to land and its merge policy asks: Review and Accept it in the Tasks pane"
        );
        assert_eq!(
            super::plain_body(
                "T1 is ready to land and its merge policy asks: Review and Accept it in the Tasks pane, or approve pull request #3 on the forge"
            ),
            "T1 is ready to land and its merge policy asks: Review and Accept it in the Tasks pane"
        );
    }

    #[test]
    fn an_unanswered_card_is_drawn_as_raised() {
        let (state, escalation) = spent_run(None);
        let drawn = card(&state, &escalation).expect("the card still needs a person");
        assert_eq!(drawn.body, escalation.body);
        assert!(
            drawn.body.contains("answer the card `review-out-1`"),
            "{}",
            drawn.body
        );
    }

    #[test]
    fn a_card_answered_with_drop_it_names_the_drop_verb_and_not_the_ask() {
        // Bug 1 of gate run #4: the ask is consumed by the answer, so a card
        // that kept pointing at it drew buttons every click of which is refused.
        let (state, escalation) = spent_run(Some("drop it"));
        let drawn = card(&state, &escalation).expect("the person still has to drop it");
        assert!(!drawn.body.contains("answer the card"), "{}", drawn.body);
        assert!(
            drawn.body.contains("you answered `drop it`"),
            "{}",
            drawn.body
        );
        assert!(!drawn.body.contains("shprd "), "{}", drawn.body);
    }

    #[test]
    fn a_card_answered_with_drop_it_goes_once_the_drop_is_recorded() {
        let (mut state, escalation) = spent_run(Some("drop it"));
        // The `shprd drop` verb records a `TaskDropped`, which folds into this.
        state.task_mut("T1").expect("the task").status = TaskStatus::Dropped;
        assert!(
            card(&state, &escalation).is_none(),
            "the verb the card named has run"
        );
    }

    #[test]
    fn a_card_answered_with_take_it_as_it_is_goes_once_the_override_is_recorded() {
        let (mut state, escalation) = spent_run(Some("take it as it is"));
        let waiting = card(&state, &escalation).expect("the person still has to accept it");
        assert!(!waiting.body.contains("shprd "), "{}", waiting.body);
        state
            .task_mut("T1")
            .expect("the task")
            .overrides
            .push(shprd_core::state::OverrideRecord {
                rule: String::from(shprd_core::rules::INTEGRATE_AFTER_FAILED_GATE),
                reason: String::from("the failure is cosmetic"),
                seq: 6,
                attempt: None,
                gate: None,
            });
        assert!(card(&state, &escalation).is_none());
    }

    #[test]
    fn a_card_answered_with_retry_stands_down_at_once() {
        // A retry is the engine's own work: the round it buys starts another
        // attempt, which is what retires the card.
        let (state, escalation) = spent_run(Some("retry with another round"));
        assert!(card(&state, &escalation).is_none());
    }

    #[test]
    fn a_card_a_newer_attempt_answered_is_history() {
        let (mut state, escalation) = spent_run(None);
        state
            .task_mut("T1")
            .expect("the task")
            .attempts
            .push(Attempt { n: 2, ..attempt(2) });
        assert!(card(&state, &escalation).is_none());
    }

    #[test]
    fn a_card_about_work_already_in_is_history() {
        for status in [TaskStatus::Integrated, TaskStatus::Dropped] {
            let (mut state, escalation) = spent_run(None);
            state.task_mut("T1").expect("the task").status = status;
            assert!(card(&state, &escalation).is_none(), "{status:?}");
        }
    }

    #[test]
    fn a_proposal_to_close_the_run_survives_the_landed_task_it_hangs_on() {
        // The run's work is done exactly when its last task has landed, so a
        // close proposal on a landed or dropped task is the run's, and shown.
        for status in [TaskStatus::Integrated, TaskStatus::Dropped] {
            let (mut state, mut escalation) = spent_run(None);
            state.task_mut("T1").expect("the task").status = status;
            escalation.body = format!(
                "T1: {}\nreason: every task landed",
                shprd_core::ask::CLOSE_PROPOSAL_QUESTION
            );
            assert!(card(&state, &escalation).is_some(), "{status:?}");
        }
    }

    #[test]
    fn a_run_wide_card_is_always_kept() {
        let mut state = RunState::default();
        let escalation = Escalation {
            task: None,
            body: String::from("the orchestrator is waiting on its own prompt"),
            default_action: String::from("answer it in its tab"),
            seq: 1,
            by_agent: false,
            at_ms: 0,
        };
        let drawn = card(&state, &escalation).expect("a run's own card is never resolved");
        assert_eq!(drawn.body, escalation.body);
        // It stays even once the run is finished: nothing else could clear it.
        state.finished = true;
        assert!(card(&state, &escalation).is_some());
    }

    #[test]
    fn a_card_about_a_step_that_keeps_failing_leaves_once_the_task_moves_on() {
        // A repeated failure names the attempt it happened in, so the card is
        // about that attempt and not about the task for ever: a new attempt
        // after the person fixed the cause retires it.
        let mut state = RunState::default();
        state.tasks.insert(
            String::from("C2"),
            task(TaskStatus::Queued, vec![attempt(1)]).into(),
        );
        let escalation = Escalation {
            task: Some(String::from("C2")),
            body: String::from(
                "C2: its `start` step has failed the same way 3 passes in a row (attempt 1): \
                 task \"C2\" path \"calc.py\" overlaps task \"C1\"",
            ),
            default_action: String::from("narrow C2's scope"),
            seq: 4,
            by_agent: false,
            at_ms: 0,
        };
        assert!(card(&state, &escalation).is_some(), "the card still holds");

        state
            .task_mut("C2")
            .expect("the task")
            .attempts
            .push(Attempt { n: 2, ..attempt(2) });
        assert!(
            card(&state, &escalation).is_none(),
            "the attempt the card was about is behind the task"
        );
    }

    #[test]
    fn a_send_back_card_is_not_treated_as_a_spent_review() {
        // A send-back that did not start offers no choices and has no ask, so
        // the answer rule never applies to it: it leaves once a newer attempt
        // exists, and not before.
        let mut state = RunState::default();
        state.tasks.insert(
            String::from("T1"),
            task(TaskStatus::Failed, vec![attempt(1)]).into(),
        );
        let escalation = Escalation {
            task: Some(String::from("T1")),
            body: format!(
                "{}no workspace \"shprd · repo\" yet",
                gate::send_back_failure_prefix("T1", 1)
            ),
            default_action: String::from("spawn it by hand"),
            seq: 9,
            by_agent: false,
            at_ms: 0,
        };
        let drawn = card(&state, &escalation).expect("the card still holds");
        assert_eq!(drawn.body, escalation.body);
    }

    // ---- kind, buttons, key (UXC-1) ----

    use super::{BRIEF_LOST, CLASH_NOTICE_MS, CardKind, card_at, is_operational_run_wide};

    /// An engine escalation about `T1` with `body` and `default_action`.
    fn raised(seq: u64, body: &str, default_action: &str) -> Escalation {
        Escalation {
            task: Some(String::from("T1")),
            body: body.to_string(),
            default_action: default_action.to_string(),
            seq,
            by_agent: false,
            at_ms: 0,
        }
    }

    /// A run holding `T1` in `status` with one attempt spawned at seq 1.
    fn run_with(status: TaskStatus) -> RunState {
        let mut state = RunState::default();
        state
            .tasks
            .insert(String::from("T1"), task(status, vec![attempt(1)]).into());
        state
    }

    #[test]
    fn many_tasks_and_escalations_read_from_one_index_and_match_the_plain_form() {
        use super::{EscalationIndex, card_at_indexed};
        let mut state = RunState::default();
        for n in 0..200 {
            let id = format!("T{n}");
            state.tasks.insert(
                id.clone(),
                task(TaskStatus::Failed, vec![attempt(1)]).into(),
            );
            for k in 0..5u64 {
                std::sync::Arc::make_mut(&mut state.escalations).push(Escalation {
                    task: Some(id.clone()),
                    body: format!(
                        "{id} lint step has failed the same way (attempt 1): boom {}",
                        u64::from(k == 4)
                    ),
                    default_action: "wait".into(),
                    seq: 10 + n * 5 + k,
                    by_agent: false,
                    at_ms: 0,
                });
            }
        }
        let index = EscalationIndex::new(&state);
        assert_eq!(index.of_task("T7").len(), 5);
        assert!(index.of_task("nope").is_empty());
        let mut drawn = 0;
        for escalation in state.escalations.iter() {
            let fast = card_at_indexed(&state, &index, escalation, 0);
            assert_eq!(fast, card_at(&state, escalation, 0));
            drawn += usize::from(fast.is_some());
        }
        assert!(drawn > 0 && drawn < state.escalations.len());
    }

    #[test]
    fn a_ready_to_land_card_says_a_failing_check_is_pre_existing() {
        use shprd_core::event::{CheckReport, ReportStatus};
        use shprd_core::state::Report;
        let mut state = run_with(TaskStatus::Reported);
        let t = state.task_mut("T1").unwrap();
        let mut check = CheckReport::passed("lint", "npm run lint");
        check.exit_code = Some(1);
        check.pre_existing = Some("pre-existing on base (abc, 62 errors on base; exit 1)".into());
        t.attempts[0].report = Some(Report {
            status: ReportStatus::Completed,
            summary: String::new(),
            tests: Vec::new(),
            checks: vec![check],
            changed_paths: Vec::new(),
            commit: None,
            skills_used: Vec::new(),
            proofs: Vec::new(),
        });
        let esc = raised(5, "T1 is ready to land: Review and Accept it", "wait");
        let card = card(&state, &esc).unwrap();
        assert!(card.body.contains("`lint` fails: pre-existing on base"));
    }

    fn ids(card: &super::Card) -> Vec<&str> {
        card.actions
            .iter()
            .map(|action| action.id.as_str())
            .collect()
    }

    #[test]
    fn alternating_failure_texts_keep_the_newest_card_drawn() {
        use super::{EscalationIndex, card_at_indexed, repeated_failure_family};
        let body = |what: &str| {
            format!(
                "T1: its `land` step has failed the same way 3 passes in a row (attempt 1): {what}"
            )
        };
        // Exercise card_at_indexed with the index built over the full log, as
        // the board does.
        let drawn = |state: &RunState, escalation: &Escalation| {
            card_at_indexed(state, &EscalationIndex::new(state), escalation, 0).is_some()
        };
        let mut state = run_with(TaskStatus::Passed);
        let x1 = raised(5, &body("X"), "retry");
        let y = raised(6, &body("Y"), "retry");
        let x2 = raised(7, &body("X"), "retry");
        let x3 = raised(8, &body("X"), "retry");
        // X and Y are one family: the step and attempt, not the error.
        assert_eq!(
            repeated_failure_family(&x1.body),
            repeated_failure_family(&y.body)
        );
        state.escalations = std::sync::Arc::new(vec![x1.clone(), y.clone(), x2.clone()]);
        assert!(!drawn(&state, &x1), "replaced by Y");
        assert!(!drawn(&state, &y), "replaced by the last X");
        assert!(
            drawn(&state, &x2),
            "the newest X is drawn: its predecessor is Y"
        );
        // X, Y, X, X: the third X repeats its immediate predecessor; the second
        // X stays the one card.
        state.escalations =
            std::sync::Arc::new(vec![x1.clone(), y.clone(), x2.clone(), x3.clone()]);
        assert!(drawn(&state, &x2));
        assert!(!drawn(&state, &x3));
        // An identical immediate predecessor is the card already drawn.
        state.escalations = std::sync::Arc::new(vec![x1.clone(), x2.clone(), x3.clone()]);
        assert!(drawn(&state, &x1));
        assert!(!drawn(&state, &x2));
        assert!(!drawn(&state, &x3));
        // A card about something else raised in between is not part of the
        // family's sequence: the repeat is still the card already drawn.
        let other = raised(6, "T1 is ready to land: Review and Accept it", "wait");
        state.escalations = std::sync::Arc::new(vec![x1.clone(), other, x2.clone()]);
        assert!(drawn(&state, &x1));
        assert!(!drawn(&state, &x2));
    }

    #[test]
    fn every_body_of_the_table_has_a_kind_and_buttons_and_an_unknown_one_can_be_asked_about() {
        use gate::{rounds_spent_prefix, send_back_failure_prefix};
        let bodies: Vec<(Escalation, TaskStatus)> = vec![
            (
                raised(5, "T1 is ready to land: Review and Accept it", "wait"),
                TaskStatus::Reported,
            ),
            (
                raised(5, &rounds_spent_prefix("T1", 1, 2), gate::ESCALATION_ACTION),
                TaskStatus::Failed,
            ),
            (
                raised(
                    5,
                    "T1: its `land` step has failed the same way 3 passes in a row (attempt 1): Couldn't merge T1: no remote",
                    "the merge is tried again",
                ),
                TaskStatus::Passed,
            ),
            (
                raised(
                    5,
                    "T1: its `start` step has failed the same way 3 passes in a row (attempt 1): x",
                    "fix it",
                ),
                TaskStatus::Queued,
            ),
            (
                raised(
                    5,
                    "T1: claude didn't start: no tab",
                    "pick the task up by hand",
                ),
                TaskStatus::Failed,
            ),
            (
                raised(
                    5,
                    "T1: the provider is out of credit",
                    "pick the task up by hand",
                ),
                TaskStatus::Working,
            ),
            (
                raised(
                    5,
                    &format!("{}no workspace", send_back_failure_prefix("T1", 1)),
                    "spawn it",
                ),
                TaskStatus::Failed,
            ),
            (
                raised(5, "review kickoff not delivered", "press Retry review"),
                TaskStatus::Reported,
            ),
            (
                raised(
                    5,
                    "T1: the reviewer's findings could not be read: bad json",
                    "decide by hand",
                ),
                TaskStatus::Reported,
            ),
            (raised(5, BRIEF_LOST, "resend"), TaskStatus::Working),
            (
                Escalation {
                    by_agent: true,
                    ..raised(5, "I am stuck on the schema", "wait")
                },
                TaskStatus::Working,
            ),
            (
                raised(5, "something nobody wrote a rule for", "wait"),
                TaskStatus::Working,
            ),
        ];
        for (escalation, status) in bodies {
            let state = run_with(status);
            let card = card_at(&state, &escalation, 0)
                .unwrap_or_else(|| panic!("no card for {:?}", escalation.body));
            assert!(
                !card.actions.is_empty(),
                "a card is never buttonless: {:?}",
                escalation.body
            );
            assert!(!card.key.is_empty());
            // No card offers what the rules refuse in the state it is drawn against.
            if status != TaskStatus::Failed {
                assert!(
                    !ids(&card).contains(&"retry"),
                    "{:?} {status:?}",
                    ids(&card)
                );
            }
            if status != TaskStatus::Reported {
                assert!(!ids(&card).contains(&"retry_review"), "{:?}", ids(&card));
            }
        }
        let state = run_with(TaskStatus::Working);
        let unknown = card_at(&state, &raised(5, "never seen before", "x"), 0).unwrap();
        assert_eq!(unknown.kind, CardKind::Decision);
        assert_eq!(ids(&unknown), ["ask_assistant", "dismiss"]);
        // A run-wide unknown body too.
        let run_wide = Escalation {
            task: None,
            ..raised(5, "never seen before", "x")
        };
        let card = card_at(&RunState::default(), &run_wide, 0).unwrap();
        assert_eq!(ids(&card), ["ask_assistant", "dismiss"]);
    }

    #[test]
    fn a_could_not_stop_card_offers_a_respawn_on_a_working_task() {
        let card = card_at(
            &run_with(TaskStatus::Working),
            &raised(5, "could not stop sh; hand-off aborted", "stop the run"),
            0,
        )
        .unwrap();
        assert_eq!(ids(&card), ["retry", "drop"]);
    }

    #[test]
    fn a_give_up_card_offers_send_back_only_on_a_failed_task() {
        let give_up = raised(
            5,
            "T1: the provider is out of credit",
            "pick the task up by hand",
        );
        let failed = card_at(&run_with(TaskStatus::Failed), &give_up, 0).unwrap();
        assert_eq!(ids(&failed), ["retry", "drop"]);
        for status in [
            TaskStatus::Working,
            TaskStatus::Reported,
            TaskStatus::Queued,
        ] {
            let card = card_at(&run_with(status), &give_up, 0).unwrap();
            assert_eq!(ids(&card), ["ask_assistant", "drop"], "{status:?}");
        }
        let review = raised(5, "review kickoff not delivered", "press Retry review");
        let reported = card_at(&run_with(TaskStatus::Reported), &review, 0).unwrap();
        assert_eq!(ids(&reported), ["retry_review", "drop"]);
        let failed = card_at(&run_with(TaskStatus::Failed), &review, 0).unwrap();
        assert_eq!(ids(&failed), ["ask_assistant", "drop"]);
    }

    /// The clash card a landing records, as `record_conflict` writes it.
    fn clash(seq: u64) -> Escalation {
        raised(
            seq,
            "T1 clashed with work that landed after it; it is being redone on top of the latest (files in conflict: a.rs, b.rs)",
            "redo the task on top of the latest",
        )
    }

    #[test]
    fn a_clash_is_a_notice_for_ten_minutes_then_a_decision_and_a_new_attempt_retires_it() {
        let mut state = run_with(TaskStatus::Failed);
        state.task_mut("T1").unwrap().touched_at_ms = 1_000_000;
        let soon = card_at(&state, &clash(6), 1_000_000 + CLASH_NOTICE_MS - 1).unwrap();
        assert_eq!(soon.kind, CardKind::Notice);
        assert_eq!(ids(&soon), ["dismiss"]);
        assert_eq!(
            soon.body,
            "T1 clashed with work that landed after it. shprd is redoing it on top of the latest. Nothing for you to do.\nFiles: a.rs, b.rs"
        );
        assert!(!soon.body.contains('`'));
        let late = card_at(&state, &clash(6), 1_000_000 + CLASH_NOTICE_MS).unwrap();
        assert_eq!(late.kind, CardKind::Decision);
        assert_eq!(ids(&late), ["retry", "drop"]);
        assert!(
            late.body.starts_with(
                "T1 clashed with work that landed after it, and the redo has not started."
            ),
            "{}",
            late.body
        );
        // The redo starting after the card retires it, at either age.
        state.task_mut("T1").unwrap().attempts.push(Attempt {
            n: 2,
            spawn_seq: Some(9),
            ..attempt(2)
        });
        assert!(card_at(&state, &clash(6), 1_000_100).is_none());
        assert!(card_at(&state, &clash(6), 9_000_000).is_none());
    }

    #[test]
    fn an_engine_card_with_no_attempt_named_retires_when_an_attempt_starts_after_it() {
        let escalation = raised(
            5,
            "T1: claude didn't start: no tab",
            "pick the task up by hand",
        );
        let mut state = run_with(TaskStatus::Failed);
        assert!(card_at(&state, &escalation, 0).is_some());
        state.task_mut("T1").unwrap().attempts.push(Attempt {
            n: 2,
            spawn_seq: Some(8),
            ..attempt(2)
        });
        assert!(card_at(&state, &escalation, 0).is_none());
        // Ready to land is about the task's work, not an attempt, so it stays.
        let ready = raised(5, "T1 is ready to land: Review and Accept it", "wait");
        assert!(card_at(&state, &ready, 0).is_some());
    }

    #[test]
    fn a_failure_that_repeats_is_one_card_that_updates_in_place() {
        // The same step failing the same way raises a card each time the error
        // text moves; the board draws only the newest, never one per pass.
        let first = raised(
            5,
            "T1: its `land` step has failed the same way 3 passes in a row (attempt 1): no remote at 10:01",
            "retry",
        );
        let second = raised(
            9,
            "T1: its `land` step has failed the same way 3 passes in a row (attempt 1): no remote at 10:02",
            "retry",
        );
        let other_step = raised(
            11,
            "T1: its `start` step has failed the same way 3 passes in a row (attempt 1): x",
            "retry",
        );
        let mut state = run_with(TaskStatus::Failed);
        state.escalations =
            std::sync::Arc::new(vec![first.clone(), second.clone(), other_step.clone()]);
        assert!(
            card_at(&state, &first, 0).is_none(),
            "the older repeat folds away"
        );
        let newest = card_at(&state, &second, 0).expect("the newest repeat is the card");
        assert!(newest.body.contains("10:02"), "{}", newest.body);
        assert!(
            card_at(&state, &other_step, 0).is_some(),
            "a different step is a card of its own"
        );
    }

    #[test]
    fn an_unchanged_failure_never_raises_a_new_card() {
        let body =
            "T1: its `land` step has failed the same way 3 passes in a row (attempt 1): no remote";
        let first = raised(5, body, "retry");
        let again = raised(9, body, "retry");
        let mut state = run_with(TaskStatus::Failed);
        state.escalations = std::sync::Arc::new(vec![first.clone(), again.clone()]);
        assert!(card_at(&state, &first, 0).is_some(), "the first card stays");
        assert!(
            card_at(&state, &again, 0).is_none(),
            "the repeat is no new card"
        );
        // Dismissing the first does not bring the identical repeat back.
        state.dismissed_needs.insert(first.seq);
        assert!(card_at(&state, &again, 0).is_none());
    }

    #[test]
    fn only_an_engine_run_wide_card_is_operational() {
        let card = |task: Option<&str>, by_agent, default_action: &str| Escalation {
            task: task.map(str::to_string),
            body: "The local `main` has commits the remote lacks".to_string(),
            default_action: default_action.to_string(),
            seq: 1,
            by_agent,
            at_ms: 0,
        };
        assert!(is_operational_run_wide(&card(None, false, "push")));
        assert!(!is_operational_run_wide(&card(None, true, "push")));
        assert!(!is_operational_run_wide(&card(Some("T1"), false, "push")));
    }
}
