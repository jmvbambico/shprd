//! Gate decisions: what a review's findings mean, and what a failed review does
//! next.
//!
//! The reviewer only *describes* findings; the decision is made here, by pure
//! functions over the finding list and the folded [`Task`]. Nothing here reads
//! the log, the clock or the environment, so a verdict is reproducible.

use crate::config::Review;
use crate::event::{EventKind, Finding, ReviewSource, Severity};
use crate::hash;
use crate::rules::INTEGRATE_AFTER_FAILED_GATE;
use crate::state::{GateResult, RunState, Task, TaskStatus};

/// The gate name review results are recorded under.
pub const REVIEW_GATE: &str = "review";

/// What a human is asked to decide when a review escalates.
///
/// It is the person's own call because each answer is a human's verb: another
/// attempt is an `agent spawn`, taking the work as it is is an `override` of
/// the review gate, and dropping it is a `drop`.
pub const ESCALATION_ACTION: &str = "retry with another round, take it as it is, or drop it";

/// How many finding titles a card repeats before it stops naming the rest.
const CARD_FINDINGS: usize = 3;

/// What one review's findings mean for an attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// True when no finding blocks integration.
    pub passed: bool,
    /// The blocking findings, in the order the reviewer reported them.
    pub blocking: Vec<Finding>,
}

/// How bad `severity` is: critical is worst, trivial is least.
fn rank(severity: Severity) -> u8 {
    match severity {
        Severity::Critical => 3,
        Severity::Major => 2,
        Severity::Minor => 1,
        Severity::Trivial => 0,
    }
}

/// Decides a review from its findings.
///
/// A finding blocks when its severity is at least as bad as `must_fix`; every
/// other finding is advice, and so is one that was already there before the
/// task (a [`crate::review::PRE_EXISTING_PREFIX`] title), whatever its severity. No findings is always a pass.
pub fn verdict(findings: &[Finding], must_fix: Severity) -> Verdict {
    let blocking: Vec<Finding> = findings
        .iter()
        .filter(|finding| {
            !finding
                .title
                .starts_with(crate::review::PRE_EXISTING_PREFIX)
        })
        .filter(|finding| rank(finding.severity) >= rank(must_fix))
        .cloned()
        .collect();
    Verdict {
        passed: blocking.is_empty(),
        blocking,
    }
}

/// How many attempts failed the `review` gate.
///
/// An attempt counts once, however many review gates it recorded.
pub fn failed_review_rounds(task: &Task) -> u32 {
    let rounds = task
        .attempts
        .iter()
        .filter(|attempt| {
            attempt
                .gates
                .iter()
                .any(|gate| gate.gate == REVIEW_GATE && !gate.passed)
        })
        .count();
    u32::try_from(rounds).unwrap_or(u32::MAX)
}

/// The blocking findings of the newest failed review any attempt of `task`
/// recorded: what a later round has to check was fixed.
///
/// Empty when no review failed, which is a first round.
pub fn earlier_findings(task: &Task) -> Vec<Finding> {
    task.attempts
        .iter()
        .rev()
        .flat_map(|attempt| attempt.gates.iter().rev())
        .find(|gate| gate.gate == REVIEW_GATE && !gate.passed)
        .map(|gate| gate.findings.clone())
        .unwrap_or_default()
}

/// How many landings failed: each attempt that ended on a failed `integrate` or
/// `ci` gate counts once, and each clash handed back to an attempt's own worker
/// counts too (the gate that recorded it is cleared when the worker hands in
/// again, so the count is kept on the attempt).
pub fn failed_landing_rounds(task: &Task) -> u32 {
    task.attempts
        .iter()
        .map(|attempt| {
            let handed_back = attempt.clash_fix.as_ref().map_or(0, |fix| fix.rounds);
            // A clash still waiting on its worker is counted in `handed_back`
            // and its gate is still in the log: one round, not two.
            let waiting = attempt.clash_fix.as_ref().is_some_and(|fix| fix.awaiting);
            let failed_now = !waiting
                && attempt.gates.iter().any(|gate| {
                    !gate.passed
                        && (gate.gate == crate::rules::LANDING_CONFLICT_GATE
                            || gate.gate == crate::rules::CI_FAILED_GATE)
                });
            handed_back.saturating_add(u32::from(failed_now))
        })
        .fold(0, u32::saturating_add)
}

/// The newest review gate `task`'s newest attempt recorded, when it failed.
///
/// A review that passed is not a failure the run has to answer, and an attempt
/// whose last review passed has nothing left to send back.
pub fn latest_failed_review(task: &Task) -> Option<&GateResult> {
    let attempt = task.latest_attempt()?;
    let gate = attempt
        .gates
        .iter()
        .rev()
        .find(|gate| gate.gate == REVIEW_GATE)?;
    (!gate.passed).then_some(gate)
}

/// What happens after a review round fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Send the task back to an agent for another attempt.
    SendBack,
    /// The review has stalled: tell the coordinator, who decides.
    Escalate,
}

/// The key two findings are compared by: the same finding written twice reads
/// the same however its case, spacing or detail changed.
fn finding_key(finding: &Finding) -> String {
    let words = |text: &str| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let at = finding.location.as_deref().map(words).unwrap_or_default();
    format!("{}|{at}", words(&finding.title))
}

/// Whether the `newest` failed review repeats a finding the `previous` one
/// already had: the same title at the same place. Only findings that block
/// count, so a minor note coming back is not a stall.
pub fn findings_repeat(previous: &[Finding], newest: &[Finding], must_fix: Severity) -> bool {
    let blocking = |finding: &&Finding| {
        !finding
            .title
            .starts_with(crate::review::PRE_EXISTING_PREFIX)
            && rank(finding.severity) >= rank(must_fix)
    };
    let before: Vec<String> = previous.iter().filter(blocking).map(finding_key).collect();
    newest
        .iter()
        .filter(blocking)
        .any(|finding| before.contains(&finding_key(finding)))
}

/// The blocking findings the newest failed review of `task` shares with the
/// failed review before it, when those two reviews are consecutive attempts.
///
/// Empty when the task has not had two failed reviews in a row, or when the
/// newest one said something new.
pub fn repeated_findings(task: &Task, must_fix: Severity) -> Vec<Finding> {
    let failed: Vec<(u32, &GateResult)> = task
        .attempts
        .iter()
        .filter_map(|attempt| {
            attempt
                .gates
                .iter()
                .rev()
                .find(|gate| gate.gate == REVIEW_GATE)
                .filter(|gate| !gate.passed)
                .map(|gate| (attempt.n, gate))
        })
        .collect();
    let [.., (before_n, before), (newest_n, newest)] = failed.as_slice() else {
        return Vec::new();
    };
    // Consecutive: the attempt right after the one that failed with it.
    if *newest_n != before_n.saturating_add(1) {
        return Vec::new();
    }
    let seen: Vec<String> = before
        .findings
        .iter()
        .filter(|finding| rank(finding.severity) >= rank(must_fix))
        .map(finding_key)
        .collect();
    newest
        .findings
        .iter()
        .filter(|finding| {
            !finding
                .title
                .starts_with(crate::review::PRE_EXISTING_PREFIX)
                && rank(finding.severity) >= rank(must_fix)
                && seen.contains(&finding_key(finding))
        })
        .cloned()
        .collect()
}

/// Decides the next step after a failed review.
///
/// A failed review always sends the task back: the round count never stops the
/// work. The stall guard is what asks the coordinator to look: the task stalls
/// when `rounds` failed rounds are spent (`tasks.review_rounds`), or when the
/// same blocking finding came back in two rounds in a row.
pub fn after_failure(task: &Task, rounds: u32, must_fix: Severity) -> Next {
    if failed_review_rounds(task) >= rounds || !repeated_findings(task, must_fix).is_empty() {
        Next::Escalate
    } else {
        Next::SendBack
    }
}

/// The provenance a review verdict carries: who reviewed, and what it read.
///
/// The reviewer is the one the review dispatch recorded, never the actor that
/// decided the review: the engine decides, but the finding's author is the
/// reviewer. The hash pins the exact bytes folded into the gate result, so a
/// reader can tell whether the packet still says what the verdict decided.
///
/// `None` means the attempt has no review request to answer — a verdict that
/// names no reviewer is not a review's.
pub fn provenance(task: &Task, attempt: u32, bytes: &[u8]) -> Option<ReviewSource> {
    let current = task.attempts.iter().find(|current| current.n == attempt)?;
    let request = current.reviews.last()?;
    Some(ReviewSource {
        // The request's own seq travels with the verdict, so a request recorded
        // after this read supersedes it instead of being answered by it.
        request_seq: request.seq,
        reviewer: request.reviewer.clone(),
        findings_sha256: hash::sha256_hex(bytes),
    })
}

/// The choices the card for a review that spent its rounds offers.
///
/// They are the person's own: another attempt is an `agent spawn`, taking the
/// work as it is is an `override` of the review gate, and dropping it is a
/// `drop`. The first is the one the engine can carry out itself once it is
/// answered.
pub const ROUNDS_SPENT_OPTIONS: [&str; 3] =
    ["retry with another round", "take it as it is", "drop it"];

/// The choices a spent landing allowance offers when the newest failure is a
/// clash with work that landed after the task: a clash cannot be taken as it
/// is, because the branch does not merge.
pub const CLASH_SPENT_OPTIONS: [&str; 2] = ["retry with another round", "drop it"];

/// Whether the newest failed gate of `task`'s newest attempt is a clash.
pub fn newest_failure_is_clash(task: &Task) -> bool {
    task.latest_attempt()
        .and_then(|attempt| attempt.gates.iter().rev().find(|gate| !gate.passed))
        .is_some_and(|gate| gate.gate == crate::rules::LANDING_CONFLICT_GATE)
}

/// The choices the card of `task`'s spent allowance offers.
pub fn spent_options(task: &Task) -> Vec<String> {
    let all: &[&str] = if newest_failure_is_clash(task) {
        &CLASH_SPENT_OPTIONS
    } else {
        &ROUNDS_SPENT_OPTIONS
    };
    all.iter().map(|choice| (*choice).to_string()).collect()
}

/// What every ask id of a dropped-dependency card begins with.
pub const DEP_DROPPED_ASK_PREFIX: &str = "dep-dropped-";

/// Every ask-id prefix the engine reads as its own card; an agent may not raise
/// a card that begins with one.
pub const ENGINE_ASK_PREFIXES: [&str; 4] = [
    DEP_DROPPED_ASK_PREFIX,
    CHECKS_STUCK_ASK_PREFIX,
    ROUNDS_SPENT_ASK_PREFIX,
    crate::review::STUCK_ASK_PREFIX,
];

/// Whether answering `ask` with `answer` releases a gate (`land anyway` on a
/// stuck-checks card, `start anyway` on a dropped-dependency card): only a
/// person may say it.
pub fn answer_releases_gate(ask: &str, answer: &str) -> bool {
    let word = answer.trim().to_ascii_lowercase();
    (ask.starts_with(CHECKS_STUCK_ASK_PREFIX) && word.starts_with("land"))
        || (ask.starts_with(DEP_DROPPED_ASK_PREFIX) && word.starts_with("start"))
}

/// The choices a dropped-dependency card offers.
pub const DEP_DROPPED_OPTIONS: [&str; 2] = ["start anyway", "drop it"];

/// The choice that lets a task start although its dependency was dropped.
pub const START_ANYWAY_CHOICE: &str = DEP_DROPPED_OPTIONS[0];

/// The id of the card a dependent raises because `dep` was dropped.
///
/// It names the dependency, so one dropped dependency has one card per
/// dependent.
pub fn dep_dropped_ask(dep: &str) -> String {
    format!("{DEP_DROPPED_ASK_PREFIX}{dep}")
}

/// The words of the card a dependent raises when `dep` was dropped.
pub fn dep_dropped_body(task: &str, dep: &str) -> String {
    format!(
        "{task}: its dependency {dep} was dropped, so it cannot land first; answer the card `{}`: start anyway, or drop it",
        dep_dropped_ask(dep),
    )
}

/// Whether the person answered `start anyway` on the card for `dep` of `task`.
pub fn dep_start_anyway(state: &RunState, task: &str, dep: &str) -> bool {
    state
        .asks
        .get(&(task.to_string(), dep_dropped_ask(dep)))
        .and_then(|ask| ask.answer.as_ref())
        .is_some_and(|answer| answer.text.trim().to_ascii_lowercase().starts_with("start"))
}

/// What every ask id of a stuck-checks card begins with.
pub const CHECKS_STUCK_ASK_PREFIX: &str = "checks-stuck-";

/// The choices a stuck-checks card offers.
pub const CHECKS_STUCK_OPTIONS: [&str; 3] = ["land anyway", "keep waiting", "drop it"];

/// How many times the engine reruns a pull request's cancelled checks (a job no
/// runner picked up) at one commit before a person is asked.
pub const MAX_CHECKS_RERUNS: u32 = 2;

/// How long a pull request's checks may stay unfinished before a person is
/// asked (45 minutes, in milliseconds).
pub const CHECKS_WAIT_MS: u64 = 45 * 60 * 1000;

/// How long a pull request may show no checks at all before a person is asked.
///
/// A workflow takes a moment to register after a push, so "no checks yet" is
/// not a finding at once; five minutes is long enough that a repository with
/// no CI, or a workflow no path filter matches, is not waited on for ever.
pub const NO_CHECKS_GRACE_MS: u64 = 5 * 60 * 1000;

/// The id of a stuck-checks card for `task` at `head`, numbered `n` (a person's
/// `keep waiting` asks for a later card after another wait).
pub fn checks_stuck_ask(head: &str, n: usize) -> String {
    let head: String = head.chars().take(12).collect();
    format!("{CHECKS_STUCK_ASK_PREFIX}{head}-{n}")
}

/// The words of the card raised when a pull request's checks never settle.
pub fn checks_stuck_body(task: &str, why: &str) -> String {
    format!(
        "{task}: {why}; answer the card: land anyway, keep waiting, or drop it. Neither the forge nor shprd can say when they will settle"
    )
}

/// The stuck-checks asks of `task` for `head`, oldest first.
fn checks_stuck_asks<'a>(
    state: &'a RunState,
    task: &str,
    head: &str,
) -> Vec<&'a crate::state::AskRecord> {
    let head: String = head.chars().take(12).collect();
    let prefix = format!("{CHECKS_STUCK_ASK_PREFIX}{head}-");
    state
        .asks
        .values()
        .filter(|ask| ask.task == task && ask.id.starts_with(&prefix))
        .collect()
}

/// The number the next stuck-checks card for `task` at `head` carries.
pub fn next_checks_stuck_number(state: &RunState, task: &str, head: &str) -> usize {
    checks_stuck_asks(state, task, head).len() + 1
}

/// Whether a stuck-checks card for `task` at `head` is open, unanswered.
pub fn checks_card_open(state: &RunState, task: &str, head: &str) -> bool {
    checks_stuck_asks(state, task, head)
        .iter()
        .any(|ask| ask.answer.is_none())
}

/// How many `keep waiting` answers `task` has at `head`: each one restarts the
/// wait, so the service re-arms its clock when this number grows.
pub fn checks_kept_waiting(state: &RunState, task: &str, head: &str) -> usize {
    checks_stuck_asks(state, task, head)
        .iter()
        .filter(|ask| {
            ask.answer
                .as_ref()
                .is_some_and(|answer| answer.text.trim().to_ascii_lowercase().starts_with("keep"))
        })
        .count()
}

/// Whether the person answered `land anyway` on a stuck-checks card for
/// `task`'s reviewed commit: the checks then no longer hold the merge, exactly
/// as an accepted red check does not.
///
/// The card names the commit it was raised for, so an answer about an older
/// commit releases nothing; a task with no reviewed commit reads any answer.
pub fn checks_land_anyway(state: &RunState, task: &Task) -> bool {
    let reviewed = crate::rules::reviewed_head(task);
    state
        .asks
        .values()
        .filter(|ask| ask.task == task.id)
        .filter_map(|ask| {
            let rest = ask.id.strip_prefix(CHECKS_STUCK_ASK_PREFIX)?;
            let answer = ask.answer.as_ref()?;
            Some((rest, answer))
        })
        .any(|(rest, answer)| {
            answer.text.trim().to_ascii_lowercase().starts_with("land")
                && reviewed.is_none_or(|head| {
                    // The id ends in `-<seq>`; what is before it is the head.
                    let named = rest.rsplit_once('-').map_or(rest, |(head, _)| head);
                    !named.is_empty() && head.starts_with(named)
                })
        })
}

/// Whether the stuck-checks card `ask` names the commit `task` is reviewed at
/// (a task with no reviewed commit reads every card as current).
pub fn checks_card_names_head(task: &Task, ask: &str) -> bool {
    let Some(rest) = ask.strip_prefix(CHECKS_STUCK_ASK_PREFIX) else {
        return false;
    };
    crate::rules::reviewed_head(task).is_none_or(|head| {
        // The id ends in `-<seq>`; what is before it is the head.
        let named = rest.rsplit_once('-').map_or(rest, |(head, _)| head);
        !named.is_empty() && head.starts_with(named)
    })
}

/// The words of a stuck-checks card raised because no checks were reported;
/// a card that says them is stale once checks exist.
pub const NO_CHECKS_PHRASE: &str = "has no checks";

/// The open stuck-checks card of `task` about "no checks", if any.
pub fn open_no_checks_card<'a>(state: &'a RunState, task: &str) -> Option<&'a str> {
    state
        .asks
        .values()
        .filter(|ask| ask.task == task && ask.answer.is_none())
        .filter(|ask| ask.id.starts_with(CHECKS_STUCK_ASK_PREFIX))
        .find(|ask| ask.text.contains(NO_CHECKS_PHRASE))
        .map(|ask| ask.id.as_str())
}

/// The id of the open card of a review whose rounds are spent, when `task`
/// waits on it: the card of its newest attempt, still unanswered.
///
/// This is what makes a row offer "Accept anyway": one press answers this
/// card with `take it as it is` (the override) and then accepts. A landing's
/// spent card and a clash are not it, because a clash cannot be taken as it is.
pub fn spent_review_card(state: &RunState, task: &Task, now_ms: u64) -> Option<String> {
    if task.status != TaskStatus::Failed || newest_failure_is_clash(task) {
        return None;
    }
    let newest = task.latest_attempt()?.n;
    state
        .asks
        .values()
        .filter(|ask| ask.task == task.id && ask.is_open_at(now_ms))
        .filter(|ask| !ask.is_retired_by_newer_attempt(task))
        .filter(|ask| !ask.id.contains("-landing-"))
        .find(|ask| {
            ask.id
                .strip_prefix(ROUNDS_SPENT_ASK_PREFIX)
                .and_then(|rest| rest.split('-').next())
                .and_then(|n| n.parse::<u32>().ok())
                == Some(newest)
        })
        .map(|ask| ask.id.clone())
}

/// The findings of `task`'s newest failed review, one line each, for a row that
/// lists what is left: the title, with its severity and where it is.
pub fn spent_findings(task: &Task) -> Vec<String> {
    latest_failed_review(task)
        .map(|gate| {
            gate.findings
                .iter()
                .filter(|finding| !finding.title.trim().is_empty())
                .map(|finding| {
                    let word = match finding.severity {
                        Severity::Critical => "critical",
                        Severity::Major => "major",
                        Severity::Minor => "minor",
                        Severity::Trivial => "trivial",
                    };
                    match &finding.location {
                        Some(at) if !at.trim().is_empty() => {
                            format!("{word}: {} ({})", finding.title.trim(), at.trim())
                        }
                        _ => format!("{word}: {}", finding.title.trim()),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The choice that takes a failed review as it is: the override.
pub const TAKE_IT_CHOICE: &str = ROUNDS_SPENT_OPTIONS[1];

/// The choice that spends one more review round.
pub const RETRY_CHOICE: &str = ROUNDS_SPENT_OPTIONS[0];

/// What every ask id that offers such a card's choices begins with.
pub const ROUNDS_SPENT_ASK_PREFIX: &str = "review-out-";

/// The id of the ask that offers a spent review's choices for `attempt`.
///
/// It names the attempt, so one failure has one card and the attempt after it
/// is a new one.
pub fn rounds_spent_ask(attempt: u32) -> String {
    format!("{ROUNDS_SPENT_ASK_PREFIX}{attempt}")
}

/// The id of the ask that offers a spent landing allowance's choices.
///
/// It begins with the review card's prefix, so every reader of that card's
/// choices reads this one too, but it is its own id: an attempt that already
/// has a `review-out-<n>` card (the person took the failed review as it is)
/// and then fails to land still gets a card for the landing. `rounds` is the
/// count of failed landings, so a later failure is a new card.
pub fn landing_spent_ask(attempt: u32, rounds: u32) -> String {
    format!("{ROUNDS_SPENT_ASK_PREFIX}{attempt}-landing-{rounds}")
}

/// The words every escalation about a landing that spent its rounds begins with.
///
/// Its own marker, so the card of a review that failed on the same attempt is
/// not mistaken for it.
pub fn landing_spent_prefix(task: &str, attempt: u32, rounds: u32) -> String {
    format!(
        "{task}: its landing of {} failed {rounds} time(s) and no round is left",
        crate::event::attempt_label(task, attempt)
    )
}

/// The card a landing that spent its rounds puts in front of a person.
pub fn landing_spent_body(task: &Task, attempt: u32, rounds: u32) -> String {
    let found = findings_line(task);
    let choices = if newest_failure_is_clash(task) {
        "retry with another round, or drop it"
    } else {
        "retry with another round, take it as it is, or drop it"
    };
    format!(
        "{}: {found}; answer the card `{}`: {choices}",
        landing_spent_prefix(&task.id, attempt, rounds),
        landing_spent_ask(attempt, rounds),
    )
}

/// The words every escalation about a stalled review begins with.
///
/// It is the marker that makes one card one card: the verdict step, the planner
/// and the watchdog all write it, and every one of them compares it before
/// writing, so one failure is told once. It names the attempt, so a second
/// failure after another round is a new card rather than a repeat. It stops
/// before the reason, which differs between a stall by repeated finding and one
/// by spent rounds, so both write the same marker.
pub fn rounds_spent_prefix(task: &str, attempt: u32, rounds: u32) -> String {
    format!(
        "{task}: its review of {} failed {rounds} time(s)",
        crate::event::attempt_label(task, attempt)
    )
}

/// The words after a stall card's marker: ` and no round is left`, or
/// `; the same finding came back, with N round(s) left`.
pub fn stall_tail(failed: u32, allowed: u32) -> String {
    match allowed.checked_sub(failed).filter(|left| *left > 0) {
        Some(_) => format!("; {}", stall_reason(failed, allowed)),
        None => format!(" and {}", stall_reason(failed, allowed)),
    }
}

/// Why a stalled review stalled, as the card words it.
///
/// `allowed` is the allowance (configured plus the rounds a coordinator
/// granted). Rounds left say the stall is a repeated finding, and the card says
/// so; `no round is left` is kept for a review whose rounds are spent.
pub fn stall_reason(failed: u32, allowed: u32) -> String {
    match allowed.checked_sub(failed).filter(|left| *left > 0) {
        Some(left) => format!("the same finding came back, with {left} round(s) left"),
        None => String::from("no round is left"),
    }
}

/// The attempt a card's body names, when `body` is one about `task`.
///
/// It is how a board tells a card that still holds from the history of a
/// failure a newer attempt has answered. Every card about an attempt names it,
/// so one rule covers a review that spent its rounds, a send-back that did not
/// start, and a step that keeps failing.
pub fn card_attempt(task: &str, body: &str) -> Option<u32> {
    // A name is `<task>·a<n>` now; bodies written before that said `attempt <n>`.
    let named = |prefix: &str, tail: &str| -> Option<u32> {
        let rest = body.strip_prefix(prefix)?;
        let (digits, rest) = rest.split_once(' ')?;
        let digits = digits.strip_prefix(&format!("{task}·a")).unwrap_or(digits);
        let attempt: u32 = digits.parse().ok()?;
        rest.starts_with(tail).then_some(attempt)
    };
    if !body.starts_with(task) {
        return None;
    }
    named(&format!("{task}: its landing of "), "failed ")
        .or_else(|| named(&format!("{task}: its review of "), "failed "))
        .or_else(|| named(&format!("{task}: its review of attempt "), "failed "))
        .or_else(|| named(&format!("{task}: sending "), "back did not start: "))
        .or_else(|| named(&format!("{task}: sending attempt "), "back did not start: "))
        // A step that keeps failing names its attempt in parentheses, after the
        // words that say what failed: `… 3 passes in a row (T1·a2): …`.
        .or_else(|| tagged_attempt(task, body))
}

/// The attempt a body marks with `(<task>·a<n>)` (or the older `(attempt <n>)`).
fn tagged_attempt(task: &str, body: &str) -> Option<u32> {
    let after = |open: &str| -> Option<u32> {
        let (_, rest) = body.split_once(open)?;
        let (digits, rest) = rest.split_once(')')?;
        rest.starts_with(':').then(|| digits.parse().ok())?
    };
    after(&format!("({task}·a")).or_else(|| after("(attempt "))
}

/// The card a stalled review raises, for the coordinator to settle.
///
/// It says why the review stalled (the same finding came back, or no round is
/// left), what failed, and the choices, so a board can draw it without knowing
/// anything about reviews. `allowed` is the review allowance, to tell the two
/// reasons apart.
pub fn rounds_spent_body(task: &Task, attempt: u32, rounds: u32, allowed: u32) -> String {
    let found = findings_line(task);
    format!(
        "{}{}: {found}; answer the card `{}`: retry with another round, take it as it is, or drop it",
        rounds_spent_prefix(&task.id, attempt, rounds),
        stall_tail(rounds, allowed),
        rounds_spent_ask(attempt),
    )
}

/// The findings a card repeats, as one phrase, taken from the newest failure.
fn findings_line(task: &Task) -> String {
    // A spent allowance may be landing send-backs: the newest failed gate of
    // the newest attempt is what the card repeats, review or landing.
    let newest_failed = latest_failed_review(task).or_else(|| {
        task.latest_attempt()
            .and_then(|attempt| attempt.gates.iter().rev().find(|gate| !gate.passed))
    });
    newest_failed
        .map(|gate| {
            gate.findings
                .iter()
                .take(CARD_FINDINGS)
                .map(|finding| finding.title.trim())
                .filter(|title| !title.is_empty())
                .collect::<Vec<_>>()
                .join("; ")
        })
        .filter(|found| !found.is_empty())
        .unwrap_or_else(|| String::from("the reviewer wrote no finding"))
}

/// The card a spent review puts in front of a person once they answered it.
///
/// The ask that offered the choices has been consumed -- answering it is what
/// takes it out of `/api/asks` -- so a card that kept pointing at it would draw
/// buttons every click of which is refused. The answer is the person's
/// decision; what is left is the verb it names, so the card says that verb and
/// nothing else. It keeps the review's own prefix, so a board still reads it as
/// the same card about the same attempt.
///
/// `answer` is the answer as the log recorded it, so `drop it` reads as *you
/// answered `drop it`: run `shprd drop T1 --reason …`*.
pub fn answered_rounds_body(task: &Task, attempt: u32, rounds: u32, answer: &str) -> String {
    let found = findings_line(task);
    let choice = answer.trim();
    format!(
        "{}: {found}; you answered `{choice}`, which has not been carried out yet: send the task \
         back, accept it or drop it from its row",
        rounds_spent_prefix(&task.id, attempt, rounds),
    )
}

/// What the id of a refused hand-in's card begins with. Builds before declared
/// paths became a hint raised these; a log may still hold one, open or not.
pub const HAND_IN_REFUSED_ASK_PREFIX: &str = "hand-in-refused-";

/// Whether `path` is protected: the files that steer agents (`AGENTS.md`,
/// `CLAUDE.md`), any GitHub workflow, shprd's own config files, and anything
/// matching one of the repo's own `globs` (`tasks.protected_paths`, see
/// [`crate::settings::protected_globs`]).
///
/// This is the one protected list. A task may change a protected path; when
/// it did not declare it, the path is flagged where the person decides (the
/// review contract, the Accept card, the pull request), never refused.
pub fn is_high_risk_path(path: &str, globs: &[String]) -> bool {
    let path = path.trim_start_matches("./");
    let name = path.rsplit('/').next().unwrap_or_default();
    let builtin = path.starts_with(".github/workflows/")
        || matches!(path, ".shprd/config.toml" | ".shprd/settings.toml")
        || matches!(name, "AGENTS.md" | "CLAUDE.md");
    builtin || globs.iter().any(|glob| glob_matches(glob, path))
}

/// The protected paths in `changed` that `declared` does not name, sorted and
/// without repeats: what a task touched in the protected list without saying
/// so. Naming a path (or a folder above it) in the task is the "says so".
pub fn protected_undeclared(
    changed: &[String],
    declared: &[String],
    globs: &[String],
) -> Vec<String> {
    let declared: Vec<String> = declared
        .iter()
        .filter_map(|entry| crate::scope::normalize(entry).ok())
        .collect();
    let mut out: Vec<String> = changed
        .iter()
        .filter_map(|path| crate::scope::normalize(path).ok())
        .filter(|path| is_high_risk_path(path, globs))
        .filter(|path| !crate::scope::within(path, &declared))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// What a flagged task's review contract, Accept card and pull request say:
/// `Touches protected paths: a, b`, or `None` when nothing is flagged.
pub fn protected_line(paths: &[String]) -> Option<String> {
    (!paths.is_empty()).then(|| format!("Touches protected paths: {}", paths.join(", ")))
}

/// A small glob: `*` matches within a segment, `**` across segments, and a
/// pattern ending in `/` matches everything under it.
pub fn glob_matches(glob: &str, path: &str) -> bool {
    // Memoised on (pattern offset, text offset): a failed state is never
    // explored twice, so several `**` cost O(pattern * text), not exponential.
    fn go(
        pattern: &[u8],
        text: &[u8],
        at: (usize, usize),
        dead: &mut std::collections::HashSet<(usize, usize)>,
    ) -> bool {
        let (pi, ti) = at;
        if dead.contains(&at) {
            return false;
        }
        let (pat, txt) = (&pattern[pi..], &text[ti..]);
        let hit = match pat.split_first() {
            None => txt.is_empty(),
            Some((b'*', rest)) if rest.first() == Some(&b'*') => {
                let after = if rest.get(1) == Some(&b'/') { 2 } else { 1 };
                (0..=txt.len()).any(|k| go(pattern, text, (pi + 1 + after, ti + k), dead))
            }
            Some((b'*', _)) => {
                let end = txt.iter().position(|c| *c == b'/').unwrap_or(txt.len());
                (0..=end).any(|k| go(pattern, text, (pi + 1, ti + k), dead))
            }
            Some((c, _)) => txt.first() == Some(c) && go(pattern, text, (pi + 1, ti + 1), dead),
        };
        if !hit {
            dead.insert(at);
        }
        hit
    }
    let glob = glob.trim().trim_start_matches("./");
    if let Some(dir) = glob.strip_suffix('/') {
        return path.starts_with(&format!("{dir}/"));
    }
    go(
        glob.as_bytes(),
        path.as_bytes(),
        (0, 0),
        &mut std::collections::HashSet::new(),
    )
}

/// The `high_risk_paths` globs of an `.agents/orchestration.yaml` text.
///
/// Reads only the one block list under that key; a missing key is no globs.
pub fn high_risk_globs_from_yaml(text: &str) -> Vec<String> {
    let mut globs = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("high_risk_paths:") {
            inside = true;
            continue;
        }
        if !inside || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(item) = trimmed.strip_prefix("- ") else {
            break;
        };
        let item = item.split(" #").next().unwrap_or(item);
        let item = item.trim().trim_matches(|c| c == '"' || c == '\'');
        if !item.is_empty() {
            globs.push(item.to_string());
        }
    }
    globs
}

/// The event a person's answer to a spent review's card carries out, if it has one.
///
/// The card's answer is the person's own decision, so no second confirmation is
/// asked: `take it as it is` is the `integrate_after_failed_gate` override the
/// `shprd override` verb would record (after which the task lands on the policy
/// it is configured with), and `drop it` is the drop. `retry` is not an event
/// of the person's: the engine spends the round it grants. `None` for any other
/// ask, any other answer, or a task the run no longer holds open.
pub fn rounds_spent_followup(task: &Task, ask: &str, answer: &str) -> Option<EventKind> {
    // A dropped dependency's card: `drop it` drops the dependent, and
    // `start anyway` is read by the spawn rule from the answer itself.
    if ask.starts_with(DEP_DROPPED_ASK_PREFIX) {
        return answer
            .trim()
            .to_ascii_lowercase()
            .starts_with("drop")
            .then(|| EventKind::TaskDropped {
                task: task.id.clone(),
                reason: format!(
                    "the person answered `{}` on the card `{ask}`",
                    answer.trim()
                ),
            });
    }
    // A stuck-checks card: `drop it` drops the task; `land anyway` and
    // `keep waiting` are read by the planner and the land step from the answer.
    // A card that names a head the task is no longer reviewed at is about work
    // that is being redone: its `drop it` drops nothing.
    if ask.starts_with(CHECKS_STUCK_ASK_PREFIX) {
        if !checks_card_names_head(task, ask) {
            return None;
        }
        return answer
            .trim()
            .to_ascii_lowercase()
            .starts_with("drop")
            .then(|| EventKind::TaskDropped {
                task: task.id.clone(),
                reason: format!(
                    "the person answered `{}` on the card `{ask}`",
                    answer.trim()
                ),
            });
    }
    let stuck = ask.starts_with(crate::review::STUCK_ASK_PREFIX);
    if !ask.starts_with(ROUNDS_SPENT_ASK_PREFIX) && !stuck {
        return None;
    }
    let choice = answer.trim();
    let lower = choice.to_ascii_lowercase();
    if lower.starts_with("take") && !stuck {
        // A clash cannot be taken as it is: the card does not offer it, and a
        // typed answer decides nothing (the branch would still not merge).
        if newest_failure_is_clash(task) {
            return None;
        }
        // The card names the attempt it was raised for: the answer accepts that
        // attempt's failed gate, and no later attempt's.
        let attempt = ask
            .strip_prefix(ROUNDS_SPENT_ASK_PREFIX)
            .map(|rest| rest.split('-').next().unwrap_or(rest))
            .and_then(|n| n.parse::<u32>().ok());
        let gate = attempt.and_then(|n| {
            task.attempts
                .iter()
                .find(|found| found.n == n)
                .and_then(|found| found.gates.iter().rfind(|gate| !gate.passed))
                .map(|gate| gate.gate.clone())
        });
        return Some(EventKind::Override {
            task: task.id.clone(),
            rule: INTEGRATE_AFTER_FAILED_GATE.to_string(),
            reason: format!("the person answered `{choice}` on the card `{ask}`"),
            attempt,
            gate,
        });
    }
    if lower.starts_with("drop") {
        return Some(EventKind::TaskDropped {
            task: task.id.clone(),
            reason: format!("the person answered `{choice}` on the card `{ask}`"),
        });
    }
    None
}

/// Whether a card's answer asks for one more review round.
///
/// The card's first choice is "retry with another round", and a person who types
/// "retry" or the whole choice is asking for exactly that. Every other answer is
/// a decision the run records and the person carries out with their own verb.
pub fn wants_another_round(answer: &str) -> bool {
    answer.trim().to_ascii_lowercase().starts_with("retry")
}

/// The answer a spent review's card was given, when a person answered it.
///
/// The card's ask id names its attempt, so one failure has one answer and a
/// later failure after another round reads its own ask.
pub fn rounds_spent_answer(state: &RunState, task: &Task, attempt: u32) -> Option<String> {
    let ask = state
        .asks
        .get(&(task.id.clone(), rounds_spent_ask(attempt)))?;
    ask.answer.as_ref().map(|answer| answer.text.clone())
}

/// Whether a spent review's answer leaves the person a verb of their own.
///
/// `drop it` and `take it as it is` are the two choices the run cannot carry
/// out: another attempt is the engine's work, but dropping and accepting are a
/// person's verbs. So an answered card whose answer is one of those keeps
/// needing the person until that verb's record is in the log.
pub fn answer_leaves_a_verb(answer: &str) -> bool {
    let choice = answer.trim().to_ascii_lowercase();
    choice.starts_with("drop") || choice.starts_with("take")
}

/// Whether the verb a spent review's answer named has been run for `task`.
///
/// `drop it` leaves a `drop`, which the fold records as the task's `Dropped`
/// status; `take it as it is` leaves an `integrate_after_failed_gate` override
/// said after the gate that failed, which is the rule that accepts one. An
/// answer in the person's own words leaves every by-hand verb, so any of them
/// having run settles it: the card's job was to name what was left, and a
/// person who did something else with the task has answered it.
pub fn rounds_spent_verb_ran(task: &Task, answer: &str) -> bool {
    let lower = answer.trim().to_ascii_lowercase();
    if lower.starts_with("drop") {
        return task.status == TaskStatus::Dropped;
    }
    let accepted = !task.overrides.is_empty()
        && task.overrides.iter().any(|record| {
            record.rule == INTEGRATE_AFTER_FAILED_GATE
                && latest_failed_review(task).is_none_or(|gate| record.seq > gate.seq)
        });
    if lower.starts_with("take") {
        return accepted;
    }
    accepted || task.status == TaskStatus::Dropped
}

/// How many review rounds a person granted `task` by answering its cards.
///
/// Each answered "retry" is one more round the task may spend, so the allowance
/// a review runs under is the configured one plus this. It is read off the fold,
/// so a granted round survives a restart exactly as the setting does.
pub fn granted_rounds(state: &RunState, task: &Task) -> u32 {
    let granted = state
        .asks
        .values()
        .filter(|ask| ask.task == task.id && ask.id.starts_with(ROUNDS_SPENT_ASK_PREFIX))
        .filter(|ask| {
            ask.answer
                .as_ref()
                .is_some_and(|answer| wants_another_round(&answer.text))
        })
        .count();
    u32::try_from(granted).unwrap_or(u32::MAX)
}

/// Whether the card of `attempt`'s stall was answered with another round: the
/// answer that lets a task whose finding came back go on.
pub fn retry_granted_for(state: &RunState, task: &Task, attempt: u32) -> bool {
    state
        .asks
        .get(&(task.id.clone(), rounds_spent_ask(attempt)))
        .and_then(|ask| ask.answer.as_ref())
        .is_some_and(|answer| wants_another_round(&answer.text))
}

/// The review rounds `task` may spend: the configured allowance, plus one for
/// every round a person granted by answering its card.
pub fn allowance(state: &RunState, task: &Task, configured: u32) -> u32 {
    configured.saturating_add(granted_rounds(state, task))
}

/// The words every escalation about a send-back that did not start begins with.
///
/// It names the attempt, so a second failure of the same attempt is one card and
/// the attempt after it is a new one.
pub fn send_back_failure_prefix(task: &str, attempt: u32) -> String {
    format!(
        "{task}: sending {} back did not start: ",
        crate::event::attempt_label(task, attempt)
    )
}

/// What recording a review's verdict comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// True when no finding blocked integration.
    pub passed: bool,
    /// How many findings blocked, in the order the reviewer reported them.
    pub blocking: usize,
    /// The events to record, in the order they must be appended: the gate
    /// result, then — when the failed round was the last one allowed — the ask
    /// for a human.
    pub events: Vec<EventKind>,
}

/// Turns a review's findings into the events the run records for them.
///
/// This is the review's whole decision, so every actor that decides one — the
/// `agent review-verdict` verb, the watchdog and the service's tick — records
/// the same events for the same file. `task` is the attempt's task as the caller
/// read it, before any of these events were appended.
pub fn decide(
    task: &Task,
    attempt: u32,
    findings: Vec<Finding>,
    source: ReviewSource,
    policy: Review,
) -> Decision {
    let decided = verdict(&findings, policy.must_fix);
    if decided.passed {
        // A pass keeps every finding it was given: minor advice is still worth
        // printing in the pull request, so an empty list would lose it.
        return Decision {
            passed: true,
            blocking: 0,
            events: vec![EventKind::GatePassed {
                task: task.id.clone(),
                attempt,
                gate: REVIEW_GATE.to_string(),
                findings,
                source: Some(source),
            }],
        };
    }
    let blocking = decided.blocking.len();
    let mut events = vec![EventKind::GateFailed {
        task: task.id.clone(),
        attempt,
        gate: REVIEW_GATE.to_string(),
        findings: findings.clone(),
        source: Some(source.clone()),
    }];
    // What happens next is read off the task as this failure leaves it, which is
    // why the failed gate is folded in here rather than left to the caller.
    let mut after = task.clone();
    if let Some(current) = after
        .attempts
        .iter_mut()
        .find(|current| current.n == attempt)
    {
        current.gates.push(GateResult {
            gate: REVIEW_GATE.to_string(),
            passed: false,
            findings,
            source: Some(source),
            seq: 0,
        });
    }
    if after_failure(&after, policy.rounds, policy.must_fix) == Next::Escalate {
        events.push(EventKind::Escalated {
            task: Some(task.id.clone()),
            body: rounds_spent_body(&after, attempt, failed_review_rounds(&after), policy.rounds),
            default_action: ESCALATION_ACTION.to_string(),
        });
    }
    Decision {
        passed: false,
        blocking,
        events,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{
        ESCALATION_ACTION, Next, REVIEW_GATE, ROUNDS_SPENT_OPTIONS, after_failure,
        answer_leaves_a_verb, answered_rounds_body, card_attempt, decide, failed_review_rounds,
        glob_matches, high_risk_globs_from_yaml, latest_failed_review, protected_line,
        protected_undeclared, provenance, repeated_findings, rounds_spent_answer, rounds_spent_ask,
        rounds_spent_body, rounds_spent_followup, rounds_spent_prefix, rounds_spent_verb_ran,
        send_back_failure_prefix, verdict,
    };
    use crate::config::Review;
    use crate::event::{EventKind, Finding, ReviewSource, Severity};
    use crate::rules::INTEGRATE_AFTER_FAILED_GATE;
    use crate::state::{Attempt, GateResult, RunState, Task, TaskStatus};

    #[test]
    fn several_double_stars_do_not_backtrack_exponentially() {
        let glob = "**/**/**/**/**/**/**/**/**/**/**/**/z.rs";
        let path = "a/".repeat(40) + "y.rs";
        let started = std::time::Instant::now();
        assert!(!glob_matches(glob, &path));
        assert!(glob_matches(glob, &("a/".repeat(40) + "z.rs")));
        assert!(glob_matches("src/**/*.rs", "src/a/b/c.rs"));
        assert!(glob_matches("**/x", "x"));
        assert!(started.elapsed().as_secs() < 2);
    }

    /// A finding of a given severity with placeholder text.
    fn finding(severity: Severity) -> Finding {
        Finding {
            severity,
            title: String::from("a finding"),
            location: None,
            detail: String::from("do something about it"),
        }
    }

    /// One gate result for the named gate.
    fn gate(name: &str, passed: bool) -> GateResult {
        GateResult {
            gate: String::from(name),
            passed,
            findings: Vec::new(),
            source: None,
            seq: 1,
        }
    }

    /// An attempt with the given gates.
    fn attempt(n: u32, gates: Vec<GateResult>) -> Attempt {
        Attempt {
            n,
            agent: String::from("w1"),
            model: None,
            worktree: String::from("/tmp/wt"),
            branch: String::from("feature/x"),
            report: None,
            gates,
            reviews: Vec::new(),
            spawn_seq: None,
            stopped: false,
            reopened: false,
            clash_fix: None,
        }
    }

    /// A task with the given attempts, as a failed review leaves it.
    fn task(attempts: Vec<Attempt>) -> Task {
        Task {
            id: String::from("T1"),
            title: String::from("a task"),
            scope: Vec::new(),
            acceptance: Vec::new(),
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
            status: TaskStatus::Failed,
            attempts,
            overrides: Vec::new(),
            carried_over: Vec::new(),
            dropped_reason: None,
            pr: None,
            approved_head: None,
            last_status: None,
            nothing_to_merge: None,
            held: false,
            mode: crate::event::TaskMode::Code,
            findings: None,
            fallbacks: Vec::new(),
            added_at_ms: 0,
            touched_at_ms: 0,
        }
    }

    /// Every severity, worst first.
    const ALL: [Severity; 4] = [
        Severity::Critical,
        Severity::Major,
        Severity::Minor,
        Severity::Trivial,
    ];

    #[test]
    fn severity_at_or_above_must_fix_blocks() {
        for (found, severity) in ALL.iter().enumerate() {
            for (floor, must_fix) in ALL.iter().enumerate() {
                let blocks = found <= floor;
                let decided = verdict(&[finding(*severity)], *must_fix);
                assert_eq!(
                    decided.passed, !blocks,
                    "{severity:?} against {must_fix:?} should block == {blocks}"
                );
                assert_eq!(decided.blocking.len(), usize::from(blocks));
            }
        }
    }

    #[test]
    fn no_findings_pass_even_at_the_strictest_setting() {
        let decided = verdict(&[], Severity::Trivial);
        assert!(decided.passed);
        assert!(decided.blocking.is_empty());
    }

    #[test]
    fn only_blocking_findings_are_reported_in_order() {
        let findings = [
            finding(Severity::Minor),
            finding(Severity::Critical),
            finding(Severity::Major),
        ];
        let decided = verdict(&findings, Severity::Major);
        assert!(!decided.passed);
        let kept: Vec<Severity> = decided
            .blocking
            .iter()
            .map(|finding| finding.severity)
            .collect();
        assert_eq!(kept, vec![Severity::Critical, Severity::Major]);
    }

    #[test]
    fn a_pre_existing_finding_never_fails_a_review_at_any_setting() {
        let mut note = finding(Severity::Critical);
        note.title = format!("{}a fault from before", crate::review::PRE_EXISTING_PREFIX);
        for must_fix in ALL {
            let decided = verdict(&[note.clone()], must_fix);
            assert!(decided.passed, "{must_fix:?}");
            assert!(decided.blocking.is_empty());
        }
        let decided = verdict(&[note, finding(Severity::Major)], Severity::Major);
        assert_eq!(decided.blocking.len(), 1, "only the real finding blocks");
    }

    #[test]
    fn earlier_findings_are_the_newest_failed_reviews_and_empty_in_round_one() {
        let first = task(vec![attempt(1, vec![])]);
        assert!(super::earlier_findings(&first).is_empty());
        let mut old = gate(REVIEW_GATE, false);
        old.findings = vec![finding(Severity::Major)];
        let mut newer = gate(REVIEW_GATE, false);
        let mut kept = finding(Severity::Critical);
        kept.title = String::from("the newest");
        newer.findings = vec![kept];
        let task = task(vec![
            attempt(1, vec![old]),
            attempt(2, vec![newer]),
            attempt(3, vec![]),
        ]);
        let found = super::earlier_findings(&task);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "the newest");
    }

    #[test]
    fn failed_review_rounds_counts_attempts_not_gates() {
        let task = task(vec![
            attempt(1, vec![gate(REVIEW_GATE, false), gate(REVIEW_GATE, false)]),
            attempt(2, vec![gate(REVIEW_GATE, false)]),
            attempt(3, vec![gate(REVIEW_GATE, true)]),
        ]);
        assert_eq!(failed_review_rounds(&task), 2);
    }

    #[test]
    fn non_review_gates_do_not_count_as_rounds() {
        let task = task(vec![attempt(
            1,
            vec![gate("lint", false), gate(REVIEW_GATE, true)],
        )]);
        assert_eq!(failed_review_rounds(&task), 0);
    }

    #[test]
    fn rounds_send_back_until_the_allowance_is_spent() {
        let one = task(vec![attempt(1, vec![gate(REVIEW_GATE, false)])]);
        assert_eq!(after_failure(&one, 2, Severity::Major), Next::SendBack);
        assert_eq!(after_failure(&one, 1, Severity::Major), Next::Escalate);
        let two = task(vec![
            attempt(1, vec![gate(REVIEW_GATE, false)]),
            attempt(2, vec![gate(REVIEW_GATE, false)]),
        ]);
        assert_eq!(after_failure(&two, 2, Severity::Major), Next::Escalate);
        assert_eq!(after_failure(&two, 3, Severity::Major), Next::SendBack);
        let none = task(Vec::new());
        assert_eq!(after_failure(&none, 1, Severity::Major), Next::SendBack);
        assert_eq!(after_failure(&none, 0, Severity::Major), Next::Escalate);
    }

    /// A failed review gate carrying one finding.
    fn failed_with(title: &str, severity: Severity) -> GateResult {
        let mut failed = gate(REVIEW_GATE, false);
        failed.findings = vec![Finding {
            severity,
            title: title.to_string(),
            location: Some(String::from("src/a.rs:1")),
            detail: String::new(),
        }];
        failed
    }

    #[test]
    fn the_same_finding_in_two_rounds_in_a_row_stalls_the_task() {
        let repeated = task(vec![
            attempt(1, vec![failed_with("Missing test", Severity::Major)]),
            attempt(2, vec![failed_with("  missing   TEST ", Severity::Major)]),
        ]);
        assert_eq!(after_failure(&repeated, 6, Severity::Major), Next::Escalate);
        assert_eq!(repeated_findings(&repeated, Severity::Major).len(), 1);
        let new_one = task(vec![
            attempt(1, vec![failed_with("Missing test", Severity::Major)]),
            attempt(2, vec![failed_with("A bug", Severity::Major)]),
        ]);
        assert_eq!(after_failure(&new_one, 6, Severity::Major), Next::SendBack);
        // A finding below the bar coming back is no stall.
        let minor = task(vec![
            attempt(1, vec![failed_with("Naming", Severity::Minor)]),
            attempt(2, vec![failed_with("Naming", Severity::Minor)]),
        ]);
        assert_eq!(after_failure(&minor, 6, Severity::Major), Next::SendBack);
        // Not consecutive: a round between did not carry it.
        let gap = task(vec![
            attempt(1, vec![failed_with("Missing test", Severity::Major)]),
            attempt(2, vec![failed_with("A bug", Severity::Major)]),
            attempt(3, vec![failed_with("Other", Severity::Major)]),
        ]);
        assert_eq!(after_failure(&gap, 6, Severity::Major), Next::SendBack);
    }

    #[test]
    fn four_distinct_failed_rounds_still_send_back_under_six() {
        let titles = ["one", "two", "three", "four"];
        let task = task(
            titles
                .iter()
                .enumerate()
                .map(|(i, title)| {
                    attempt(
                        u32::try_from(i + 1).unwrap(),
                        vec![failed_with(title, Severity::Major)],
                    )
                })
                .collect(),
        );
        assert_eq!(failed_review_rounds(&task), 4);
        assert_eq!(after_failure(&task, 6, Severity::Major), Next::SendBack);
        assert_eq!(after_failure(&task, 4, Severity::Major), Next::Escalate);
    }

    /// A review source naming `request_seq` and the bytes it decided.
    fn source(request_seq: u64, bytes: &[u8]) -> ReviewSource {
        ReviewSource {
            reviewer: String::from("reviewer"),
            findings_sha256: crate::hash::sha256_hex(bytes),
            request_seq,
        }
    }

    /// A task whose one attempt was reported and reviewed, waiting on a verdict.
    fn reviewed_task() -> Task {
        let mut attempt = attempt(1, Vec::new());
        attempt.reviews.push(crate::state::ReviewRequest {
            reviewer: String::from("reviewer"),
            degraded: false,
            note: None,
            head: None,
            seq: 7,
            at_ms: 0,
        });
        let mut reviewed = task(vec![attempt]);
        reviewed.status = TaskStatus::Reported;
        reviewed
    }

    /// The policy the tests decide under: a major finding blocks, two rounds.
    fn policy() -> Review {
        Review {
            must_fix: Severity::Major,
            rounds: 2,
        }
    }

    #[test]
    fn a_clean_review_decides_one_passing_gate() {
        let reviewed = reviewed_task();
        let decided = decide(&reviewed, 1, Vec::new(), source(7, b"[]"), policy());
        assert!(decided.passed);
        assert_eq!(decided.blocking, 0);
        assert_eq!(decided.events.len(), 1, "{:?}", decided.events);
        match &decided.events[0] {
            EventKind::GatePassed {
                task,
                attempt,
                gate,
                findings,
                source,
            } => {
                assert_eq!(task, "T1");
                assert_eq!(*attempt, 1);
                assert_eq!(gate, REVIEW_GATE);
                assert!(findings.is_empty());
                assert_eq!(source.as_ref().map(|source| source.request_seq), Some(7));
            }
            other => panic!("a pass is a passed gate, got {other:?}"),
        }
    }

    #[test]
    fn a_blocking_review_fails_and_sends_the_task_back() {
        let reviewed = reviewed_task();
        let decided = decide(
            &reviewed,
            1,
            vec![finding(Severity::Critical)],
            source(7, b"[{}]"),
            policy(),
        );
        assert!(!decided.passed);
        assert_eq!(decided.blocking, 1);
        assert_eq!(decided.events.len(), 1, "one round is still a send-back");
        assert!(matches!(decided.events[0], EventKind::GateFailed { .. }));
    }

    #[test]
    fn the_last_allowed_round_asks_a_human_too() {
        // An attempt that already spent one of the two rounds: this failure is
        // the second, so a person is asked in the same decision.
        let mut reviewed = reviewed_task();
        reviewed
            .attempts
            .insert(0, attempt(1, vec![gate(REVIEW_GATE, false)]));
        reviewed.attempts.last_mut().expect("an attempt").n = 2;
        let decided = decide(
            &reviewed,
            2,
            vec![finding(Severity::Critical)],
            source(7, b"[{}]"),
            policy(),
        );
        assert!(!decided.passed);
        assert_eq!(decided.events.len(), 2, "{:?}", decided.events);
        match &decided.events[1] {
            EventKind::Escalated {
                task,
                body,
                default_action,
            } => {
                assert_eq!(task.as_deref(), Some("T1"));
                let prefix = rounds_spent_prefix("T1", 2, 2);
                assert!(body.starts_with(&prefix), "{body}");
                assert!(body.contains("a finding"), "it names what failed: {body}");
                assert!(body.contains("retry with another round"), "{body}");
                assert!(!body.contains("shprd "), "no CLI commands: {body}");
                assert_eq!(default_action, ESCALATION_ACTION);
            }
            other => panic!("the last round asks for a human, got {other:?}"),
        }
    }

    #[test]
    fn a_card_names_the_findings_it_can_and_stops() {
        // A reviewer that wrote four findings gets three named, so one verbose
        // review cannot spill the whole board.
        let mut failed = attempt(1, Vec::new());
        failed.gates.push(GateResult {
            gate: String::from(REVIEW_GATE),
            passed: false,
            findings: (1..=4)
                .map(|n| Finding {
                    severity: Severity::Major,
                    title: format!("finding {n}"),
                    location: None,
                    detail: String::new(),
                })
                .collect(),
            source: None,
            seq: 5,
        });
        let body = rounds_spent_body(&task(vec![failed]), 1, 2, 2);
        assert!(body.contains("finding 1; finding 2; finding 3"), "{body}");
        assert!(!body.contains("finding 4"), "{body}");
    }

    #[test]
    fn a_stall_card_says_why_it_stalled() {
        let failed = attempt(1, vec![gate(REVIEW_GATE, false)]);
        let found = task(vec![failed]);
        // A repeated finding with rounds left: says so, never "no round is left".
        let repeated = rounds_spent_body(&found, 2, 2, 6);
        assert!(
            repeated.contains("the same finding came back, with 4 round(s) left"),
            "{repeated}"
        );
        assert!(!repeated.contains("no round is left"), "{repeated}");
        // Rounds spent: the old words, and only then.
        let spent = rounds_spent_body(&found, 2, 6, 6);
        assert!(spent.contains("and no round is left"), "{spent}");
        assert!(!spent.contains("the same finding"), "{spent}");
        // Both are the one card of the attempt, so the marker and the attempt read.
        assert!(repeated.starts_with(&rounds_spent_prefix("T1", 2, 2)));
        assert!(spent.starts_with(&rounds_spent_prefix("T1", 2, 6)));
        assert_eq!(card_attempt("T1", &repeated), Some(2));
        assert_eq!(card_attempt("T1", &spent), Some(2));
    }

    #[test]
    fn a_passing_review_has_no_failure_to_answer() {
        let passed = attempt(1, vec![gate(REVIEW_GATE, true)]);
        assert!(latest_failed_review(&task(vec![passed])).is_none());
        let failed = attempt(1, vec![gate(REVIEW_GATE, false)]);
        assert!(latest_failed_review(&task(vec![failed])).is_some());
    }

    #[test]
    fn a_card_names_the_attempt_every_kind_of_card_is_about() {
        // The staleness rule a board reads is one rule for every card about an
        // attempt: a review that spent its rounds, and a send-back that did not
        // start.
        let spent = rounds_spent_prefix("T1", 3, 2);
        assert_eq!(card_attempt("T1", &spent), Some(3));
        let failed = send_back_failure_prefix("T1", 4);
        assert_eq!(card_attempt("T1", &failed), Some(4));
        // A step that keeps failing names its attempt in parentheses: a card
        // about one attempt leaves the board once the task is on another.
        let repeated = "T1: its `start` step has failed the same way 3 passes in a row (attempt 2): \
                        task \"T1\" path \"calc.py\" overlaps task \"T0\"";
        assert_eq!(card_attempt("T1", repeated), Some(2));
        // Anything else is not a card about an attempt, and a card for another
        // task is not this task's.
        assert_eq!(
            card_attempt("T1", &rounds_spent_prefix("T1", 3, 2)),
            Some(3)
        );
        assert_eq!(
            card_attempt("T1", &send_back_failure_prefix("T1", 4)),
            Some(4)
        );
        assert_eq!(
            card_attempt("T1", "T1: its `start` step failed (T1·a2): x"),
            Some(2)
        );
        assert_eq!(card_attempt("T1", "T1 is ready to land"), None);
        assert_eq!(card_attempt("T2", &spent), None);
        assert_eq!(
            card_attempt("T1", "T1: sending attempt x back did not start: "),
            None
        );
        // A body that is not this task's at all is never its card.
        assert_eq!(
            card_attempt("T1", "T2: its `start` step failed (attempt 1): x"),
            None
        );
    }

    #[test]
    fn provenance_pins_the_review_the_verdict_answers() {
        let reviewed = reviewed_task();
        let pinned = provenance(&reviewed, 1, b"[]").expect("the request is there");
        assert_eq!(pinned.request_seq, 7);
        assert_eq!(pinned.reviewer, "reviewer");
        assert_eq!(pinned.findings_sha256, crate::hash::sha256_hex(b"[]"));
        assert!(
            provenance(&reviewed, 2, b"[]").is_none(),
            "an attempt nobody reviewed has no provenance"
        );
    }

    /// A task whose one attempt spent its rounds, as the failure leaves it.
    fn spent(task: &str, attempt: u32) -> Task {
        let mut failed = attempt_of(attempt, vec![gate(REVIEW_GATE, false)]);
        failed.gates[0].findings = vec![Finding {
            severity: Severity::Major,
            title: String::from("No evidence that test_calc.py still passes"),
            location: None,
            detail: String::new(),
        }];
        let mut found = task_of(task, vec![failed]);
        found.status = TaskStatus::Failed;
        found
    }

    /// One attempt of a task, with the given gates.
    fn attempt_of(n: u32, gates: Vec<GateResult>) -> Attempt {
        attempt(n, gates)
    }

    /// A task under the given id with the given attempts.
    fn task_of(id: &str, attempts: Vec<Attempt>) -> Task {
        Task {
            id: id.to_string(),
            ..task(attempts)
        }
    }

    /// A run whose ask `id` of `task` was answered with `answer`.
    fn answered_state(task: &str, id: &str, answer: Option<&str>) -> RunState {
        let mut state = RunState::default();
        std::sync::Arc::make_mut(&mut state.asks).insert(
            (task.to_string(), id.to_string()),
            crate::state::AskRecord {
                id: id.to_string(),
                task: task.to_string(),
                kind: crate::ask::AskKind::Question,
                text: String::from("what now"),
                options: ROUNDS_SPENT_OPTIONS
                    .iter()
                    .map(|choice| (*choice).to_string())
                    .collect(),
                created_at_ms: 1,
                expires_at_ms: None,
                raised_seq: 1,
                answer: answer.map(|text| crate::state::AskAnswerRecord {
                    text: text.to_string(),
                    seq: 2,
                }),
            },
        );
        state
    }

    #[test]
    fn an_answered_card_names_no_cli_verb() {
        let found = spent("T1", 2);
        let body = answered_rounds_body(&found, 2, 2, "I will look at it tomorrow");
        assert!(body.starts_with(&rounds_spent_prefix("T1", 2, 2)), "{body}");
        assert!(!body.contains("answer the card"), "{body}");
        assert!(
            body.contains("you answered `I will look at it tomorrow`"),
            "{body}"
        );
        assert!(!body.contains("shprd "), "no CLI commands: {body}");
        assert!(
            body.contains("No evidence that test_calc.py still passes"),
            "{body}"
        );
    }

    #[test]
    fn take_and_drop_answers_carry_themselves_out() {
        let found = spent("T1", 1);
        let ask = rounds_spent_ask(1);
        match rounds_spent_followup(&found, &ask, " Take it as it is ") {
            Some(EventKind::Override {
                task,
                rule,
                reason,
                attempt,
                gate,
            }) => {
                assert_eq!(attempt, Some(1), "the card names attempt 1");
                assert!(gate.is_some(), "the failed gate it was asked about");
                assert_eq!(task, "T1");
                assert_eq!(rule, INTEGRATE_AFTER_FAILED_GATE);
                assert!(reason.contains("person answered"), "{reason}");
            }
            other => panic!("take it is an override, got {other:?}"),
        }
        assert!(matches!(
            rounds_spent_followup(&found, &ask, "drop it"),
            Some(EventKind::TaskDropped { .. })
        ));
        // A retry is the engine's own work; another ask is not this card.
        assert!(rounds_spent_followup(&found, &ask, "retry with another round").is_none());
        assert!(rounds_spent_followup(&found, "plan-1", "take it as it is").is_none());
    }

    #[test]
    fn the_orchestration_yaml_gives_its_high_risk_globs() {
        let yaml = "name: x\nhigh_risk_paths:\n  - \"infra/**\"  # prod\n  - '*.lock'\nother: 1\n";
        assert_eq!(high_risk_globs_from_yaml(yaml), ["infra/**", "*.lock"]);
        assert!(high_risk_globs_from_yaml("name: x\n").is_empty());
    }

    #[test]
    fn this_repos_own_list_flags_docs_and_github_but_not_crates() {
        let globs = high_risk_globs_from_yaml(include_str!("../../../.agents/orchestration.yaml"));
        for path in [
            "docs/plan.md",
            ".github/workflows/ci.yml",
            "assets/logo.svg",
            "LICENSE",
            "README.md",
            "data/skills/compat.toml",
            "rust-toolchain.toml",
        ] {
            let flagged = protected_undeclared(&[path.to_string()], &[], &globs);
            assert_eq!(flagged, [path], "{path} is protected");
            assert_eq!(
                protected_line(&flagged),
                Some(format!("Touches protected paths: {path}"))
            );
        }
        let crates = ["crates/shprd-core/src/gate.rs".to_string()];
        assert!(protected_undeclared(&crates, &[], &globs).is_empty());
    }

    #[test]
    fn only_drop_and_take_leave_the_person_a_verb() {
        assert!(answer_leaves_a_verb("drop it"));
        assert!(answer_leaves_a_verb("  Take it as it is "));
        // A retry is the engine's own work, so the card stands down at once.
        assert!(!answer_leaves_a_verb("retry with another round"));
        assert!(!answer_leaves_a_verb("retry"));
    }

    #[test]
    fn the_answer_a_retry_card_was_given_is_read_off_the_fold() {
        let found = spent("T1", 2);
        let id = rounds_spent_ask(2);
        let open = answered_state("T1", &id, None);
        assert_eq!(
            rounds_spent_answer(&open, &found, 2),
            None,
            "nobody answered"
        );
        let answered = answered_state("T1", &id, Some("drop it"));
        assert_eq!(
            rounds_spent_answer(&answered, &found, 2).as_deref(),
            Some("drop it")
        );
        // The ask names its attempt, so another failure reads its own answer.
        assert_eq!(rounds_spent_answer(&answered, &found, 1), None);
    }

    #[test]
    fn the_card_a_person_answered_stands_down_once_its_verb_ran() {
        let mut found = spent("T1", 1);
        assert!(
            !rounds_spent_verb_ran(&found, "drop it"),
            "nothing was run yet"
        );
        found.status = TaskStatus::Dropped;
        assert!(rounds_spent_verb_ran(&found, "drop it"));

        let mut found = spent("T1", 1);
        assert!(!rounds_spent_verb_ran(&found, "take it as it is"));
        found.overrides.push(crate::state::OverrideRecord {
            rule: String::from(INTEGRATE_AFTER_FAILED_GATE),
            reason: String::from("the failure is cosmetic"),
            seq: 9,
            attempt: None,
            gate: None,
        });
        assert!(rounds_spent_verb_ran(&found, "take it as it is"));
        // A drop settles any answer, including one in the person's own words.
        let mut dropped = spent("T1", 1);
        dropped.status = TaskStatus::Dropped;
        assert!(rounds_spent_verb_ran(
            &dropped,
            "I will look at it tomorrow"
        ));
    }

    #[test]
    fn the_built_in_protected_list_is_general_and_the_repos_globs_add_to_it() {
        let none: Vec<String> = Vec::new();
        for path in [
            "AGENTS.md",
            "CLAUDE.md",
            "sub/AGENTS.md",
            ".github/workflows/ci.yml",
            ".shprd/config.toml",
            ".shprd/settings.toml",
        ] {
            assert!(super::is_high_risk_path(path, &none), "{path}");
        }
        for path in [
            "package.json",
            "go.mod",
            "go.sum",
            ".agents/orchestration.yaml",
        ] {
            assert!(!super::is_high_risk_path(path, &none), "{path}");
        }
        let globs = vec!["package.json".to_string(), "infra/**".to_string()];
        assert!(super::is_high_risk_path("package.json", &globs));
        assert!(super::is_high_risk_path("infra/a/b.tf", &globs));
        assert!(!super::is_high_risk_path("web/package.json", &globs));
    }

    #[test]
    fn an_undeclared_protected_path_is_flagged_and_a_declared_one_is_not() {
        let globs = vec!["docs/".to_string(), ".github/**".to_string()];
        let changed = vec![
            "src/a.rs".to_string(),
            "docs/plan.md".to_string(),
            "AGENTS.md".to_string(),
            ".github/workflows/ci.yml".to_string(),
            "Cargo.lock".to_string(),
        ];
        assert_eq!(
            protected_undeclared(&changed, &["src".to_string()], &globs),
            vec![".github/workflows/ci.yml", "AGENTS.md", "docs/plan.md"]
        );
        assert_eq!(
            protected_undeclared(
                &changed,
                &["docs".to_string(), "AGENTS.md".to_string()],
                &globs
            ),
            vec![".github/workflows/ci.yml"]
        );
        assert_eq!(
            protected_line(&["AGENTS.md".to_string()]).as_deref(),
            Some("Touches protected paths: AGENTS.md")
        );
        assert_eq!(protected_line(&[]), None);
    }
}
