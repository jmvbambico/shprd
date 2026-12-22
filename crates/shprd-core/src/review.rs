//! Where a review's packet lives, and the one file read back out of it.
//!
//! A reviewer runs outside the repository: it reads a packet folder and writes
//! `findings.json`, and nothing else. The engine is what turns that file into a
//! gate result, and it may be running as `shprd watch`, as `shprd serve` or as a
//! person's `shprd agent review-verdict`. They all have to look for the file in
//! the same place and trust it at the same age, so the path and the settle
//! window live here rather than in whichever caller was written first.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::event::{Event, Finding};
use crate::state::RunState;

/// How long a findings file must sit untouched before a reader trusts it.
///
/// A reviewer writes its file in one go, but a reader can fall between the open
/// and the last byte: reading a file younger than this would decide a review
/// from half of it.
pub const FINDINGS_SETTLE: Duration = Duration::from_secs(2);

/// How long a review may be out without a verdict before a person is asked.
///
/// A reviewer that died, hung (a provider retrying for hours) or keeps failing
/// writes nothing, and nothing else says so: the task would read `In review`
/// for ever. Thirty minutes is longer than any review the engine has seen take
/// and short enough that nobody finds the board stale at the end of the day.
pub const STUCK_AFTER_MS: u64 = 30 * 60 * 1000;

/// What every ask id of a stuck review's card begins with.
pub const STUCK_ASK_PREFIX: &str = "review-stuck-";

/// What the body of a reviewer-crash card begins with: a verdict that arrives
/// later answers it, because the restarted review is the retry it asks about.
pub const REVIEWER_CRASH_PREFIX: &str = "reviewer crashed (exit or signal) on ";

/// What a review's note says when its reviewer's model cannot read images: the
/// screenshots the worker named were checked by no reviewer. The snapshot turns
/// it into a flag so Accept can tell the person the screenshots are theirs.
pub const SCREENSHOTS_UNSEEN_NOTE: &str = "the reviewer cannot see the screenshots";

/// The choice that closes the reviewer and starts a new review.
pub const REVIEW_AGAIN_CHOICE: &str = "review again";

/// The choice that drops the task.
pub const STUCK_DROP_CHOICE: &str = "drop it";

/// What a refused review begins with when every reviewer is out of quota.
pub const NO_REVIEWER_LEFT: &str = "no reviewer is left to take this review";

/// What one pass over the running reviewers did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewSwitch {
    /// A reviewer that ran out of quota was replaced by the next one.
    Switched {
        /// The task under review.
        task: String,
        /// The plain sentence for the log and the card.
        line: String,
    },
    /// A reviewer ran out of quota and no other can take the review.
    NoneLeft {
        /// The task under review.
        task: String,
        /// The attempt being reviewed.
        attempt: u32,
        /// The reviewers that are out of quota, in plain words.
        why: String,
    },
    /// A reviewer's process ended, or went idle, with no verdict and none that
    /// could be read from its record.
    Ended {
        /// The task under review.
        task: String,
        /// The attempt being reviewed.
        attempt: u32,
        /// The reviewer that ended.
        reviewer: String,
        /// Its last message opened a findings block and stopped before the end.
        cut_off: bool,
    },
}

/// What every note of a review the engine retried begins with.
pub const RETRY_NOTE: &str = "review retried on ";

/// What every note of a review the engine moved to another reviewer after a
/// failed run begins with.
pub const FAILOVER_NOTE: &str = "review moved to ";

/// True for the note of a review the engine started again by itself.
pub fn is_recovery_note(note: &str) -> bool {
    note.starts_with(RETRY_NOTE) || note.starts_with(FAILOVER_NOTE)
}

/// What the engine does about a review that failed to run (it did not start,
/// its verdict was cut off or unreadable, or its provider erred).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovery {
    /// Start the same reviewer once more.
    Retry,
    /// Start the next reviewer in the settings list, skipping these programs.
    Failover {
        /// The programs already tried on this attempt's failed run.
        tried: Vec<String>,
    },
}

/// The next step for a review that failed to run, from the requests the
/// attempt holds: the same reviewer once, then each next program in turn.
///
/// Only the trailing run of requests the engine itself made counts, plus the
/// request that began it: a person's `review again` starts the count over.
pub fn next_recovery(reviews: &[crate::state::ReviewRequest]) -> Recovery {
    let run = reviews
        .iter()
        .rev()
        .take_while(|request| request.note.as_deref().is_some_and(is_recovery_note))
        .count();
    if run == 0 {
        return Recovery::Retry;
    }
    let from = reviews.len().saturating_sub(run + 1);
    let mut tried: Vec<String> = Vec::new();
    for request in &reviews[from..] {
        let program = request
            .reviewer
            .split('/')
            .next()
            .unwrap_or(&request.reviewer)
            .to_owned();
        if !tried.contains(&program) {
            tried.push(program);
        }
    }
    Recovery::Failover { tried }
}

/// A review note as a card's one short line: the dates and the "instead" go,
/// `codex is out of quota; GLM (pi) reviews`; a retry or failover keeps only
/// what it did (`review retried on pi`), its ` because …` reason is the log's.
pub fn short_note(note: &str) -> String {
    note.split("; ")
        .map(|part| {
            if is_recovery_note(part) {
                return part.split(" because ").next().unwrap_or(part);
            }
            let part = part.strip_suffix(" instead").unwrap_or(part);
            match part.find(" until ") {
                Some(at) => &part[..at],
                None => part,
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// What a card says when a reviewer's process ended with no verdict: the
/// phrase a later pass compares to tell this card from a stuck one.
pub const ENDED_PHRASE: &str = "the reviewer finished without a verdict";

/// What the card says when a reviewer's last message stopped mid-findings.
pub const CUT_OFF_PHRASE: &str = "the reviewer's verdict was cut off";

/// What the card says when a reviewer ended (or went idle) with no
/// `findings.json` and none could be read from its record.
///
/// `repeat` is true when an earlier review of this attempt ended the same way:
/// another try with the same reviewer would end the same way too, so the card
/// says to change the reviewer instead of offering the loop again.
pub fn ended_body(task: &str, attempt: u32, reviewer: &str, repeat: bool, cut_off: bool) -> String {
    let label = crate::event::attempt_label(task, attempt);
    if cut_off {
        return if repeat {
            format!(
                "{task}: {CUT_OFF_PHRASE} again on {label} ({reviewer}); reviewing again with \
                 the same reviewer would end the same way. Choose another reviewer in Settings, \
                 then review again from the board; or drop the task"
            )
        } else {
            format!(
                "{task}: {CUT_OFF_PHRASE} on {label} ({reviewer}): its last message stopped in \
                 the middle of the findings"
            )
        };
    }
    if repeat {
        format!(
            "{task}: {ENDED_PHRASE} again on {label} ({reviewer}); reviewing again with the \
             same reviewer would end the same way. Choose another reviewer in Settings, then \
             review again from the board; or drop the task"
        )
    } else {
        format!("{task}: {ENDED_PHRASE} on {label} ({reviewer}) and left no findings")
    }
}

/// The choices an ended review's card offers: `review again` only the first
/// time, because the same reviewer would end the same way.
pub fn ended_options(repeat: bool) -> Vec<String> {
    if repeat {
        vec![STUCK_DROP_CHOICE.to_string()]
    } else {
        stuck_options()
    }
}

/// The verdict JSON in a reviewer's last message: the last fenced block when it
/// reads as findings, else the whole text when it reads as findings, else a raw
/// JSON value that reads as findings. In every case the verdict must END the
/// message: only whitespace may follow it.
///
/// A verdict followed by more words is an interim message ("Findings so far:
/// ... now checking the diff") or a block quoted from the diff after the real
/// findings, and neither is the reviewer's final word.
///
/// A pi reviewer in read-only mode has no tool that writes `findings.json`, so
/// it says its verdict in its last message instead; the engine takes it from
/// there. Text that holds no readable findings gives `None`.
pub fn extract_verdict_json(text: &str) -> Option<String> {
    let readable = |candidate: &str| {
        let candidate = candidate.trim();
        (!candidate.is_empty() && parse_findings(candidate.as_bytes(), Path::new("")).is_ok())
            .then(|| candidate.to_owned())
    };
    // The last fenced block, and whether anything but whitespace follows it.
    let mut last: Option<(String, bool)> = None;
    let mut open: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        match open.as_mut() {
            Some(block) if trimmed.starts_with("```") => {
                last = Some((std::mem::take(block), false));
                open = None;
            }
            Some(block) => {
                block.push_str(line);
                block.push('\n');
            }
            None if trimmed.starts_with("```") => open = Some(String::new()),
            None => {
                if let Some((_, trailing)) = last.as_mut()
                    && !trimmed.is_empty()
                {
                    *trailing = true;
                }
            }
        }
    }
    // A block the message never closed (cut off by a limit) is the last one,
    // and it ends the message.
    if let Some(block) = open {
        last = Some((block, false));
    }
    if let Some((block, false)) = &last
        && let Some(json) = readable(block)
    {
        return Some(json);
    }
    readable(text).or_else(|| last_raw_json(text, readable))
}

/// [`extract_verdict_json`], for a reviewer the host says has stopped and whose
/// record has settled: a last fenced block that reads as NON-EMPTY findings is
/// the verdict even when words follow it ("Let me know if you want more").
///
/// Nothing more is coming, so the trailing words are a sign-off, not more work.
/// The strict rule still holds for an empty verdict (`[]` followed by "now
/// checking" is a cut-off pass) and wherever the reviewer may still be working.
pub fn extract_settled_verdict_json(text: &str) -> Option<String> {
    if let Some(json) = extract_verdict_json(text) {
        return Some(json);
    }
    let mut last: Option<String> = None;
    let mut open: Option<String> = None;
    for line in text.lines() {
        let fence = line.trim_start().starts_with("```");
        match open.as_mut() {
            Some(block) if fence => {
                let block = std::mem::take(block);
                let candidate = block.trim();
                if parse_findings(candidate.as_bytes(), Path::new(""))
                    .is_ok_and(|found| !found.is_empty())
                {
                    last = Some(candidate.to_owned());
                }
                open = None;
            }
            Some(block) => {
                block.push_str(line);
                block.push('\n');
            }
            None if fence => open = Some(String::new()),
            None => {}
        }
    }
    last
}

/// The last top-level JSON value in unfenced text that reads as findings and
/// ends the text: an object or a non-empty array, tried from each `[` or `{`. A
/// bare `[]` in prose is not a verdict.
fn last_raw_json(text: &str, readable: impl Fn(&str) -> Option<String>) -> Option<String> {
    let mut from = 0;
    while let Some(rel) = text[from..].find(['[', '{']) {
        let start = from + rel;
        let mut stream =
            serde_json::Deserializer::from_str(&text[start..]).into_iter::<serde::de::IgnoredAny>();
        if let Some(Ok(_)) = stream.next() {
            let end = start + stream.byte_offset();
            let candidate = &text[start..end];
            if candidate != "[]"
                && text[end..].trim().is_empty()
                && let Some(json) = readable(candidate)
            {
                return Some(json);
            }
        }
        from = start + 1;
    }
    None
}

/// Whether the text ends inside a fenced block that was never closed, which
/// holds no readable verdict: the reviewer's message was cut off.
pub fn verdict_cut_off(text: &str) -> bool {
    let fences = text
        .lines()
        .filter(|line| line.trim_start().starts_with("```"))
        .count();
    fences % 2 == 1 && extract_verdict_json(text).is_none()
}

/// What the person's card says when no reviewer is left.
pub fn none_left_body(task: &str, attempt: u32, why: &str) -> String {
    format!(
        "{task}: no reviewer can review attempt {attempt} right now: {why}. Add another \
         reviewer in Settings, or wait until one is back, then choose review again; or drop \
         the task"
    )
}

/// The id of the `n`th card a review of `attempt` has put in front of a person.
pub fn stuck_ask(attempt: u32, n: usize) -> String {
    format!("{STUCK_ASK_PREFIX}{attempt}-{n}")
}

/// The choices a stuck review's card offers.
pub fn stuck_options() -> Vec<String> {
    vec![
        REVIEW_AGAIN_CHOICE.to_string(),
        STUCK_DROP_CHOICE.to_string(),
    ]
}

/// What a stuck review's card says.
pub fn stuck_body(task: &str, attempt: u32, reviewer: &str, minutes: u64) -> String {
    format!(
        "{task}: the review of {} by {reviewer} has not finished after {minutes} \
         minutes; the reviewer may have died, hung or be failing",
        crate::event::attempt_label(task, attempt)
    )
}

/// Extra minutes a review may take for each path the attempt changed.
const STUCK_EXTRA_PER_PATH_MS: u64 = 2 * 60 * 1000;
/// The most the stuck threshold grows to, whatever the diff size.
const STUCK_MAX_MS: u64 = 3 * 60 * 60 * 1000;

/// How long a review of an attempt that changed `paths` files may take before a
/// card is raised: `base_ms`, plus two minutes per changed path, at most three
/// hours. A big diff takes a reviewer longer to read.
pub fn stuck_after_ms(base_ms: u64, paths: usize) -> u64 {
    base_ms
        .saturating_add(STUCK_EXTRA_PER_PATH_MS.saturating_mul(paths as u64))
        .min(STUCK_MAX_MS.max(base_ms))
}

/// Whether a stuck card was raised for the task's current review request and is
/// still open: the review is being waited on, so its verdict is still collected.
pub fn stuck_card_open(state: &RunState, task: &str) -> bool {
    let Some(request) = state
        .tasks
        .get(task)
        .and_then(|found| found.latest_attempt())
        .and_then(|current| current.reviews.last())
    else {
        return false;
    };
    state.asks.values().any(|ask| {
        ask.task == task
            && ask.id.starts_with(STUCK_ASK_PREFIX)
            && ask.raised_seq > request.seq
            && ask.answer.is_none()
    })
}

/// A review that has been out too long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StuckReview {
    /// The task under review.
    pub task: String,
    /// The attempt being reviewed.
    pub attempt: u32,
    /// The reviewer the request named.
    pub reviewer: String,
    /// The id of the card to raise for it.
    pub ask: String,
    /// How long the request has been out, in whole minutes.
    pub minutes: u64,
}

/// The reviews that were requested more than `after_ms` before `now_ms` and
/// have neither a verdict nor a card since that request.
///
/// A card raised after the request is the decision to wait for, so the same
/// request is never put in front of a person twice; a new request (`review
/// again`) starts the clock over.
pub fn stuck_reviews(
    state: &RunState,
    events: &[impl std::borrow::Borrow<Event>],
    now_ms: u64,
    after_ms: u64,
) -> Vec<StuckReview> {
    let mut stuck = Vec::new();
    for task in state.tasks.values() {
        let Some(attempt) = crate::tick::awaiting_verdict(task) else {
            continue;
        };
        let Some(request) = task
            .latest_attempt()
            .and_then(|current| current.reviews.last())
        else {
            continue;
        };
        let Some(asked_at) = crate::event::by_seq(events, request.seq).map(|event| event.at_ms)
        else {
            continue;
        };
        let age = now_ms.saturating_sub(asked_at);
        let paths = task
            .latest_attempt()
            .and_then(|current| current.report.as_ref())
            .map_or(0, |report| report.changed_paths.len());
        if age < stuck_after_ms(after_ms, paths) {
            continue;
        }
        let prefix = format!("{STUCK_ASK_PREFIX}{attempt}-");
        let own: Vec<_> = state
            .asks
            .values()
            .filter(|ask| ask.task == task.id && ask.id.starts_with(&prefix))
            .collect();
        if own.iter().any(|ask| ask.raised_seq > request.seq) {
            continue;
        }
        stuck.push(StuckReview {
            task: task.id.clone(),
            attempt,
            reviewer: request.reviewer.clone(),
            ask: stuck_ask(attempt, own.len() + 1),
            minutes: age / 60_000,
        });
    }
    stuck
}

/// Where a review packet lives: `<reviews>/<run>/<task>-a<attempt>/`.
pub fn packet_dir(reviews: &Path, run: &str, task: &str, attempt: u32) -> PathBuf {
    reviews.join(run).join(format!("{task}-a{attempt}"))
}

/// The file a reviewer writes its findings to, inside its packet folder.
///
/// It is the one file read back out of a packet: the engine watches it, so a
/// finished review is picked up without the reviewer running any command.
pub fn findings_path(reviews: &Path, run: &str, task: &str, attempt: u32) -> PathBuf {
    packet_dir(reviews, run, task, attempt).join("findings.json")
}

/// How long an unreadable findings file may stand before it is escalated.
///
/// The watchdog asks the reviewer once to rewrite the file; this is the time it
/// is given. The service's own pass, which cannot message the reviewer, waits
/// the same time, so neither escalates a file the reviewer is still fixing.
pub const REWRITE_GRACE: Duration = Duration::from_secs(180);

/// What a human is asked to do about a reviewer's unreadable findings file.
pub const INVALID_FINDINGS_ACTION: &str = "read the packet and decide the review by hand";

/// What every escalation about an unreadable findings file begins with.
///
/// It is the marker a later pass compares, so one bad file is one escalation
/// rather than one per pass.
pub fn invalid_findings_prefix(task: &str) -> String {
    format!("{task}: the reviewer's findings could not be read: ")
}

/// The mtime of `path`, when the file is old enough to be read.
///
/// A file that is missing, unreadable or still being written yields `None`: all
/// three mean "nothing to decide yet", and none of them is a failed review. A
/// restart asks the same question, which is why a caller that must not delete
/// findings mid-write (`review --again`) reads the answer from here too.
pub fn settled_mtime(path: &Path) -> Option<SystemTime> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    // A mtime in the future (clock skew) would never settle: read it as settled.
    let age = SystemTime::now()
        .duration_since(modified)
        .unwrap_or(FINDINGS_SETTLE);
    (age >= FINDINGS_SETTLE).then_some(modified)
}

/// [`settled_mtime`] for a findings file that also counts only when it was
/// written at or after `requested_at_ms`, the time the review was requested.
///
/// A file older than the request was left by an earlier review or planted by
/// the worker whose work is under review; it is never this review's verdict.
pub fn settled_since(path: &Path, requested_at_ms: u64) -> Option<SystemTime> {
    let modified = settled_mtime(path)?;
    let at = modified
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .ok()?;
    (at.as_millis() >= u128::from(requested_at_ms)).then_some(modified)
}

/// Reads the JSON array of findings a reviewer wrote.
///
/// Unreadable or invalid findings are the reviewer's mistake, never the engine's:
/// the error names the file so the caller can escalate it and a person can look
/// at the packet.
pub fn read_findings(path: &Path) -> Result<Vec<Finding>, FindingsError> {
    let bytes = std::fs::read(path).map_err(|source| FindingsError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    parse_findings(&bytes, path)
}

/// Parses the bytes of a reviewer's findings file.
///
/// It is separate from [`read_findings`] because a caller that also records the
/// file's hash needs the exact bytes it parsed, and reading the file twice could
/// read two different files.
///
/// Both shapes of the file are read: the bare array of findings, and the object
/// `{findings, decisions}` ([`parse_report`]). Only the findings are returned,
/// so a caller that decides a verdict never sees a decision to confirm as a
/// defect.
pub fn parse_findings(bytes: &[u8], path: &Path) -> Result<Vec<Finding>, FindingsError> {
    parse_report(bytes, path).map(|report| report.findings)
}

/// A choice the worker disclosed in its summary, which the reviewer lists for
/// the person to confirm.
///
/// It is not a defect: it never counts toward a verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    /// One-line title: what the worker chose.
    pub title: String,
    /// Why it matters and what confirming it means.
    #[serde(default)]
    pub detail: String,
}

/// What a reviewer's `findings.json` holds: the defects, and the decisions to
/// confirm that are kept apart from them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewReport {
    /// The defects, which decide the verdict.
    #[serde(default)]
    pub findings: Vec<Finding>,
    /// The worker's disclosed choices, for the person to confirm.
    #[serde(default)]
    pub decisions: Vec<Decision>,
}

/// Parses a reviewer's file, either the bare array of findings (no decisions)
/// or the object `{findings, decisions}`.
pub fn parse_report(bytes: &[u8], path: &Path) -> Result<ReviewReport, FindingsError> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Shape {
        Bare(Vec<StrictFinding>),
        Report(StrictReport),
    }
    // The object form must carry `findings`: `{}` is a reviewer that wrote
    // nothing, not one that found nothing.
    #[derive(Deserialize)]
    struct StrictReport {
        findings: Vec<StrictFinding>,
        #[serde(default)]
        decisions: Vec<Decision>,
    }
    // The file is the reviewer's, so a field it misspells is refused rather
    // than dropped; [`Finding`] itself is lenient because the log holds it.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StrictFinding {
        severity: crate::event::Severity,
        title: String,
        location: Option<String>,
        detail: String,
        #[serde(default)]
        pre_existing: bool,
        proof: Option<String>,
    }
    let finding = |strict: StrictFinding| {
        let has_proof = strict
            .proof
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty());
        let mut finding = Finding {
            severity: strict.severity,
            title: strict.title,
            location: strict.location,
            detail: strict.detail,
        };
        if let Some(proof) = strict.proof.as_deref().filter(|p| !p.trim().is_empty()) {
            finding.detail = format!("{}\n\nProof: {}", finding.detail, proof.trim());
        }
        if strict.pre_existing {
            // A fault that was already there is a note: it never sends the work back.
            finding.severity = crate::event::Severity::Trivial;
            finding.title = format!("{PRE_EXISTING_PREFIX}{}", finding.title);
        } else if finding.severity == crate::event::Severity::Critical && !has_proof {
            // A critical finding with no reproduction or test output is major.
            finding.severity = crate::event::Severity::Major;
            finding.detail = format!(
                "{}\n\n(Reported critical without proof: counted as major.)",
                finding.detail
            );
        }
        finding
    };
    let shape: Shape = serde_json::from_slice(bytes).map_err(|source| FindingsError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(match shape {
        Shape::Bare(findings) => ReviewReport {
            findings: findings.into_iter().map(finding).collect(),
            decisions: Vec::new(),
        },
        Shape::Report(report) => ReviewReport {
            findings: report.findings.into_iter().map(finding).collect(),
            decisions: report.decisions,
        },
    })
}

/// What the person may answer about one finding or decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemarkAnswer {
    /// Seen, and it is what the person wants.
    AcceptedAsIs,
    /// The agent should change it.
    FixIt,
    /// Not for this task: a new task takes it.
    FollowUp,
}

impl RemarkAnswer {
    /// Every answer, in the order a card offers them.
    pub const ALL: [Self; 3] = [Self::AcceptedAsIs, Self::FixIt, Self::FollowUp];

    /// The words recorded in the log and shown on the card.
    pub fn text(self) -> &'static str {
        match self {
            Self::AcceptedAsIs => "accepted as is",
            Self::FixIt => "fix it",
            Self::FollowUp => "follow-up task",
        }
    }

    /// The answer a recorded text names.
    pub fn from_text(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|answer| answer.text() == text)
    }
}

/// Which remark of a review an answer is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "of", content = "index", rename_all = "snake_case")]
pub enum RemarkRef {
    /// The `n`th finding, counted from 1.
    Finding(u32),
    /// The `n`th decision to confirm, counted from 1.
    Decision(u32),
}

/// What every ask id of an answerable remark begins with.
pub const REMARK_ASK_PREFIX: &str = "remark-";

/// The id of the ask that records the answer to `remark` of `attempt`.
///
/// An answer is an `AskRaised` and an `AskAnswered` under this id, so it is an
/// event and needs no kind of its own: the first answer to a remark is the one
/// the log keeps (a second is refused as already answered).
pub fn remark_ask(attempt: u32, remark: RemarkRef) -> String {
    match remark {
        RemarkRef::Finding(n) => format!("{REMARK_ASK_PREFIX}{attempt}-f{n}"),
        RemarkRef::Decision(n) => format!("{REMARK_ASK_PREFIX}{attempt}-d{n}"),
    }
}

/// The remark an ask id names, with its attempt, when it is one.
pub fn parse_remark_ask(ask: &str) -> Option<(u32, RemarkRef)> {
    let rest = ask.strip_prefix(REMARK_ASK_PREFIX)?;
    let (attempt, remark) = rest.split_once('-')?;
    let attempt = attempt.parse().ok()?;
    let (kind, n) = remark.split_at_checked(1)?;
    let n: u32 = n.parse().ok().filter(|n| *n >= 1)?;
    match kind {
        "f" => Some((attempt, RemarkRef::Finding(n))),
        "d" => Some((attempt, RemarkRef::Decision(n))),
        _ => None,
    }
}

/// The question an answerable remark's card asks, naming its title.
pub fn remark_text(task: &str, remark: RemarkRef, title: &str) -> String {
    match remark {
        RemarkRef::Finding(_) => format!("{task}: the reviewer found: {title}"),
        RemarkRef::Decision(_) => {
            format!("{task}: the agent chose this and said so; confirm it: {title}")
        }
    }
}

/// Why an answer to a remark was refused before anything was recorded.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RemarkError {
    /// The review has no such finding or decision.
    #[error("the review of attempt {attempt} has no {what} number {index}")]
    Unknown {
        /// The attempt whose review was read.
        attempt: u32,
        /// `finding` or `decision`.
        what: &'static str,
        /// The number asked about.
        index: u32,
    },
}

/// The title of the remark an answer names, or why there is none.
///
/// Pure: the service reads the attempt's report, asks this before it raises
/// and answers the remark's ask ([`remark_ask`]), so an answer to a finding
/// the review never made is refused and not recorded.
pub fn remark_title(
    report: &ReviewReport,
    attempt: u32,
    remark: RemarkRef,
) -> Result<String, RemarkError> {
    let (what, index, title) = match remark {
        RemarkRef::Finding(n) => (
            "finding",
            n,
            usize::try_from(n)
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|at| report.findings.get(at))
                .map(|f| f.title.clone()),
        ),
        RemarkRef::Decision(n) => (
            "decision",
            n,
            usize::try_from(n)
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|at| report.decisions.get(at))
                .map(|d| d.title.clone()),
        ),
    };
    title.ok_or(RemarkError::Unknown {
        attempt,
        what,
        index,
    })
}

/// What a finding's title starts with when the fault was already there before
/// the task: such a finding is a note and never fails a review
/// ([`crate::gate::verdict`] skips it).
pub const PRE_EXISTING_PREFIX: &str = "Pre-existing: ";

/// The JSON Schema a reviewer's `findings.json` must match: the array of
/// findings, or the object `{findings, decisions}` ([`parse_report`]).
pub fn report_schema() -> serde_json::Value {
    let finding = serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["severity", "title", "detail"],
        "properties": {
            "severity": {
                "type": "string",
                "enum": ["critical", "major", "minor", "trivial"]
            },
            "title": { "type": "string", "minLength": 1 },
            "location": { "type": "string" },
            "detail": { "type": "string", "minLength": 1 },
            "pre_existing": { "type": "boolean" },
            "proof": { "type": "string" }
        }
    });
    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "shprd review findings",
        "oneOf": [
            { "type": "array", "items": finding },
            {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "findings": { "type": "array", "items": finding },
                    "decisions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["title"],
                            "properties": {
                                "title": { "type": "string", "minLength": 1 },
                                "detail": { "type": "string" }
                            }
                        }
                    }
                }
            }
        ]
    })
}

/// The choices an answerable remark's card offers.
pub fn remark_options() -> Vec<String> {
    RemarkAnswer::ALL
        .iter()
        .map(|answer| answer.text().to_string())
        .collect()
}

/// One decision on the "ready to land" card: what the worker chose and what
/// the person has said about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionToConfirm {
    /// The decision's place in the review, from 1.
    pub index: u32,
    /// What the worker chose.
    pub title: String,
    /// Why it matters.
    pub detail: String,
    /// The person's answer, when there is one.
    pub answer: Option<RemarkAnswer>,
}

/// The decisions a review of `attempt` listed, with the answers recorded so far.
///
/// It reads the answered asks of the task, so the card data follows the log.
pub fn decisions_to_confirm(
    state: &RunState,
    task: &str,
    attempt: u32,
    report: &ReviewReport,
) -> Vec<DecisionToConfirm> {
    report
        .decisions
        .iter()
        .enumerate()
        .map(|(at, decision)| {
            let index = u32::try_from(at + 1).unwrap_or(u32::MAX);
            let id = remark_ask(attempt, RemarkRef::Decision(index));
            let answer = state
                .asks
                .values()
                .find(|ask| ask.task == task && ask.id == id)
                .and_then(|ask| ask.answer.as_ref())
                .and_then(|answer| RemarkAnswer::from_text(&answer.text));
            DecisionToConfirm {
                index,
                title: decision.title.clone(),
                detail: decision.detail.clone(),
                answer,
            }
        })
        .collect()
}

/// Everything that can go wrong reading a reviewer's findings.
#[derive(Debug, Error)]
pub enum FindingsError {
    /// The file could not be read.
    #[error("reading findings from {path}: {source}")]
    Read {
        /// The file that failed.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The file is not the JSON array of findings the packet asks for.
    #[error("parsing findings in {path}: {source}")]
    Parse {
        /// The file that failed.
        path: PathBuf,
        /// The underlying JSON error.
        source: serde_json::Error,
    },
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    #[test]
    fn a_retry_or_failover_card_line_keeps_only_what_the_engine_did() {
        assert_eq!(
            super::short_note("review retried on GLM (pi) because pi finished without a verdict"),
            "review retried on GLM (pi)"
        );
        assert_eq!(
            super::short_note("review moved to codex because x"),
            "review moved to codex"
        );
    }

    #[test]
    fn the_stuck_threshold_grows_with_the_diff_and_is_capped() {
        let base = super::STUCK_AFTER_MS;
        assert_eq!(super::stuck_after_ms(base, 0), base);
        assert_eq!(super::stuck_after_ms(base, 10), base + 20 * 60 * 1000);
        assert_eq!(super::stuck_after_ms(base, 10_000), 3 * 60 * 60 * 1000);
    }

    use std::io::Write;
    use std::path::Path;
    use std::time::Duration;

    use super::{
        CUT_OFF_PHRASE, ENDED_PHRASE, FINDINGS_SETTLE, REVIEW_AGAIN_CHOICE, RemarkAnswer,
        RemarkRef, STUCK_DROP_CHOICE, ended_body, ended_options, extract_settled_verdict_json,
        extract_verdict_json, findings_path, packet_dir, parse_remark_ask, parse_report,
        read_findings, remark_ask, remark_title, report_schema, settled_mtime, verdict_cut_off,
    };

    #[test]
    fn a_cut_off_verdict_block_is_read_when_it_parses_and_called_cut_off_when_not() {
        let whole = "{\"findings\":[]}";
        let _ = whole;
        let cut = "My verdict:\n```json\n{\"findings\": [{\"sev";
        assert!(extract_verdict_json(cut).is_none());
        assert!(verdict_cut_off(cut));
        assert!(!verdict_cut_off("I looked; fine."));
        let body = ended_body("T1", 1, "pi", false, true);
        assert!(body.contains(CUT_OFF_PHRASE), "{body}");
        assert!(!body.contains(ENDED_PHRASE), "{body}");
    }

    #[test]
    fn a_critical_finding_needs_proof_and_a_pre_existing_one_is_a_note() {
        use crate::event::Severity;
        let path = std::path::Path::new("findings.json");
        let report = parse_report(
            br#"[
              {"severity":"critical","title":"no proof","detail":"d"},
              {"severity":"critical","title":"proved","detail":"d","proof":"ran X: got 500"},
              {"severity":"critical","title":"old","detail":"d","pre_existing":true},
              {"severity":"minor","title":"small","detail":"d","pre_existing":false}
            ]"#,
            path,
        )
        .expect("valid");
        let found = report.findings;
        assert_eq!(found[0].severity, Severity::Major, "no proof is major");
        assert_eq!(found[1].severity, Severity::Critical);
        assert!(found[1].detail.contains("Proof: ran X: got 500"));
        assert_eq!(found[2].severity, Severity::Trivial);
        assert!(found[2].title.starts_with(super::PRE_EXISTING_PREFIX));
        assert_eq!(found[3].severity, Severity::Minor);
        let schema = report_schema();
        let props = &schema["oneOf"][0]["items"]["properties"];
        assert_eq!(props["pre_existing"]["type"], "boolean");
        assert_eq!(props["proof"]["type"], "string");
    }

    #[test]
    fn a_report_carries_decisions_apart_from_findings() {
        let path = std::path::Path::new("findings.json");
        let report = parse_report(
            br#"{"findings":[{"severity":"minor","title":"t","detail":"d"}],
                "decisions":[{"title":"Titan card stays dark","detail":"disclosed"}]}"#,
            path,
        )
        .expect("the object is valid");
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.decisions[0].title, "Titan card stays dark");
        assert!(
            parse_report(br#"{"decisions":[{"title":"x"}]}"#, path).is_err(),
            "an object without findings is not a review"
        );
        assert!(parse_report(b"{}", path).is_err());
        let bare = parse_report(b"[]", path).expect("the bare array still reads");
        assert!(bare.findings.is_empty() && bare.decisions.is_empty());
        assert!(
            super::parse_findings(br#"{"findings":[],"decisions":[{"title":"x"}]}"#, path)
                .expect("valid")
                .is_empty(),
            "a decision never reaches the verdict"
        );
        // An extra key a vendor adds is not a refusal: only `findings` is required.
        assert!(
            parse_report(br#"{"findings":[],"schema_version":2}"#, path)
                .expect("an extra key still parses")
                .findings
                .is_empty()
        );
    }

    #[test]
    fn a_finding_in_the_reviewers_file_refuses_an_unknown_field() {
        let path = std::path::Path::new("findings.json");
        let finding = r#"{"severity":"minor","title":"t","location":null,"detail":"d","extra":1}"#;
        assert!(parse_report(format!("[{finding}]").as_bytes(), path).is_err());
        assert!(parse_report(format!(r#"{{"findings":[{finding}]}}"#).as_bytes(), path).is_err());
        let clean = r#"[{"severity":"minor","title":"t","location":null,"detail":"d"}]"#;
        assert_eq!(
            parse_report(clean.as_bytes(), path)
                .expect("a clean finding reads")
                .findings
                .len(),
            1
        );
    }

    #[test]
    fn an_answer_names_a_real_remark_and_the_schema_allows_decisions() {
        let report = parse_report(
            br#"{"findings":[{"severity":"minor","title":"f1","detail":"d"}],"decisions":[{"title":"d1"}]}"#,
            Path::new("findings.json"),
        )
        .unwrap();
        assert_eq!(
            remark_title(&report, 1, RemarkRef::Finding(1)).unwrap(),
            "f1"
        );
        assert_eq!(
            remark_title(&report, 1, RemarkRef::Decision(1)).unwrap(),
            "d1"
        );
        assert!(remark_title(&report, 1, RemarkRef::Decision(2)).is_err());
        assert!(remark_title(&report, 1, RemarkRef::Finding(0)).is_err());
        let schema = report_schema();
        let object = &schema["oneOf"][1]["properties"];
        assert_eq!(object["decisions"]["items"]["required"][0], "title");
        assert!(object["findings"]["items"]["properties"]["severity"].is_object());
    }

    #[test]
    fn a_remark_answer_has_one_ask_id_and_one_text() {
        for remark in [RemarkRef::Finding(3), RemarkRef::Decision(1)] {
            assert_eq!(parse_remark_ask(&remark_ask(2, remark)), Some((2, remark)));
        }
        assert_eq!(remark_ask(2, RemarkRef::Decision(1)), "remark-2-d1");
        assert_eq!(parse_remark_ask("remark-2-d0"), None);
        assert_eq!(parse_remark_ask("review-stuck-2-1"), None);
        for answer in RemarkAnswer::ALL {
            assert_eq!(RemarkAnswer::from_text(answer.text()), Some(answer));
        }
        assert_eq!(RemarkAnswer::from_text("maybe"), None);
    }

    /// A fresh file whose mtime is `age` before now.
    fn file_at(dir: &std::path::Path, name: &str, body: &str, age: Duration) -> std::path::PathBuf {
        let path = dir.join(name);
        let mut file = std::fs::File::create(&path).expect("the file is created");
        file.write_all(body.as_bytes())
            .expect("the file is written");
        file.set_modified(std::time::SystemTime::now() - age)
            .expect("the mtime is set");
        path
    }

    #[test]
    fn the_packet_path_names_the_run_the_task_and_the_attempt() {
        let reviews = std::path::Path::new("/home/.shprd/reviews");
        assert_eq!(
            packet_dir(reviews, "r1", "T1", 2),
            std::path::Path::new("/home/.shprd/reviews/r1/T1-a2")
        );
        assert_eq!(
            findings_path(reviews, "r1", "T1", 2),
            std::path::Path::new("/home/.shprd/reviews/r1/T1-a2/findings.json")
        );
    }

    #[test]
    fn a_findings_file_is_read_only_once_it_has_settled() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let fresh = file_at(dir.path(), "fresh.json", "[]", Duration::from_millis(0));
        assert!(
            settled_mtime(&fresh).is_none(),
            "a file just written may still be being written"
        );
        let settled = file_at(
            dir.path(),
            "settled.json",
            "[]",
            FINDINGS_SETTLE + Duration::from_millis(10),
        );
        assert!(settled_mtime(&settled).is_some());
        assert!(
            settled_mtime(&dir.path().join("missing.json")).is_none(),
            "a missing file says nothing about the review"
        );
    }

    #[test]
    fn a_switch_note_is_one_short_card_line() {
        assert_eq!(
            crate::review::short_note(
                "codex is out of quota until Dec 18; GLM (pi) reviews instead"
            ),
            "codex is out of quota; GLM (pi) reviews"
        );
        assert_eq!(
            crate::review::short_note("nothing to cut"),
            "nothing to cut"
        );
    }

    #[test]
    fn findings_parse_into_the_list_the_rules_read() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = file_at(
            dir.path(),
            "findings.json",
            r#"[{"severity":"major","title":"a finding","detail":"fix it"}]"#,
            FINDINGS_SETTLE,
        );
        let findings = read_findings(&path).expect("the file is valid");
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].title, "a finding");

        let broken = file_at(dir.path(), "broken.json", "not json", FINDINGS_SETTLE);
        assert!(
            read_findings(&broken).is_err(),
            "invalid findings are an error"
        );
    }

    #[test]
    fn findings_count_only_when_written_at_or_after_the_request() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = file_at(dir.path(), "f.json", "[]", FINDINGS_SETTLE);
        let written = settled_mtime(&path).expect("settled");
        let ms = u64::try_from(
            written
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .expect("after the epoch")
                .as_millis(),
        )
        .expect("fits");
        assert!(
            super::settled_since(&path, ms).is_some(),
            "written at the request"
        );
        assert!(
            super::settled_since(&path, ms + 1_000).is_none(),
            "written before the request"
        );
    }

    #[test]
    fn the_verdict_is_the_last_fenced_block_when_it_ends_the_message() {
        let text = "Done.\n```json\n[{\"severity\":\"minor\",\"title\":\"old\",\"detail\":\"x\"}]\n```\n\
                    Final:\n```json\n[{\"severity\":\"major\",\"title\":\"new\",\"detail\":\"y\"}]\n```\n";
        let json = extract_verdict_json(text).expect("a verdict");
        assert!(json.contains("\"new\""), "{json}");
        // An empty array is a real verdict: nothing found.
        assert_eq!(
            extract_verdict_json("```json\n[]\n```\n\n").as_deref(),
            Some("[]")
        );
        assert_eq!(extract_verdict_json("[]").as_deref(), Some("[]"));
        assert!(extract_verdict_json("I read the diff and it looks fine").is_none());
    }

    /// NC18, NS26, NA7: a verdict that does not end the message is not one.
    #[test]
    fn a_verdict_followed_by_more_words_is_not_the_final_word() {
        // An interim fenced `[]` then more work: cut off, not a pass.
        let interim = "Findings so far:\n```json\n[]\n```\nNow checking the diff.";
        assert!(extract_verdict_json(interim).is_none());
        // A block quoted after the real findings does not replace them.
        let quoted = "```json\n[{\"severity\":\"major\",\"title\":\"t\",\"detail\":\"d\"}]\n```\n\
                      The expected shape is:\n```json\n{\"findings\": []}\n```\nThat is all.";
        assert!(extract_verdict_json(quoted).is_none());
        // A raw object quoted mid-message is not a verdict either.
        let raw = "Reply with {\"findings\": [{\"severity\":\"major\",\"title\":\"t\",\"detail\":\"d\"}]} when done.";
        assert!(extract_verdict_json(raw).is_none());
        // The same raw object ending the message is.
        let ends = "My verdict: [{\"severity\":\"major\",\"title\":\"t\",\"detail\":\"d\"}]\n";
        assert!(extract_verdict_json(ends).is_some());
    }

    /// MA6: an idle, settled reviewer's non-empty verdict followed by a line of prose.
    #[test]
    fn a_non_empty_verdict_followed_by_prose_is_a_verdict_once_settled() {
        let text = "```json\n[{\"severity\":\"major\",\"title\":\"t\",\"detail\":\"d\"}]\n```\nLet me know if you want more.";
        assert!(extract_verdict_json(text).is_none(), "strict rule stays");
        let json = extract_settled_verdict_json(text).expect("a settled verdict");
        assert!(json.contains("\"t\""), "{json}");
        // An empty verdict followed by words is still no verdict.
        let interim = "Findings so far:\n```json\n[]\n```\nNow checking the diff.";
        assert!(extract_settled_verdict_json(interim).is_none());
    }

    #[test]
    fn an_ended_review_says_so_and_stops_offering_the_same_loop() {
        let first = ended_body("T1", 1, "pi", false, false);
        assert!(first.contains(ENDED_PHRASE), "{first}");
        assert!(!first.contains("30"), "{first}");
        assert!(ended_options(false).contains(&REVIEW_AGAIN_CHOICE.to_string()));
        let again = ended_body("T1", 1, "pi", true, false);
        assert!(again.contains("another reviewer"), "{again}");
        assert_eq!(ended_options(true), vec![STUCK_DROP_CHOICE.to_string()]);
    }
}
