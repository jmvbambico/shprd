// The per-task pull-request body is adapted from shepherdr (MIT),
// mods/tasks/bin/herdr_task/github.py (pr_body), commit a3f327a.
// Copyright (c) 2026 Elias Stravik
// https://github.com/eliasstravik/shepherdr
//
//! The pull-request body: the log, rendered as Markdown.
//!
//! Two shapes. [`pr_body`] is the run's own pull request, the one the
//! integration branch used to land from. [`task_pr_body`] is one task's pull
//! request, which is how work lands from M8.3 on: its own branch, its base, its
//! hand-in and the gates it passed.
//!
//! Facts only. Every row comes from an event, so a reviewer can check the body
//! against `run.jsonl` line by line; nothing here summarises, praises or
//! guesses.

use shprd_core::event::{Event, EventKind, Finding, Severity};
use shprd_core::gate::REVIEW_GATE;
use shprd_core::state::{OverrideRecord, RunState, Task, TaskStatus};

/// The Markdown body describing `state`, as recorded in `events`.
///
/// Sections: `## Tasks` (one row per task with agent, model, integrated
/// commits, reported tests and skills used), `## Dropped` (every task a human
/// dropped, with the reason they gave), `## Gates` (every attempt's gates,
/// each with its pass or fail and its findings), `## Overrides` (every override
/// event) and
/// `## Escalations` (the count, then the bodies). A section with nothing to
/// report says `none`.
pub fn pr_body(state: &RunState, events: &[Event]) -> String {
    pr_body_flagged(state, events, &[])
}

/// [`pr_body`] with the integration branch's undeclared protected paths: one
/// line, `Touches protected paths: …`, under `## Protected paths`, so the person
/// gating the pull request sees them. Nothing is flagged when `protected` is
/// empty, and the section then says `none`.
pub fn pr_body_flagged(state: &RunState, events: &[Event], protected: &[String]) -> String {
    let mut out: Vec<String> = Vec::new();
    // A research or chat task landed nothing, so the pull request does not list it.
    let tasks: Vec<&Task> = state
        .tasks
        .values()
        .map(|t| &**t)
        .filter(|task| task.mode.changes_code())
        .collect();
    out.push("## Summary".to_string());
    out.push(String::new());
    let summaries = summary_lines(&tasks);
    if summaries.is_empty() {
        out.push("none".to_string());
    } else {
        out.extend(summaries);
    }

    out.push(String::new());
    out.push("## Tasks".to_string());
    out.push(String::new());
    if tasks.is_empty() {
        out.push("none".to_string());
    } else {
        out.push("| id | title | agent | model | commits | tests | skills |".to_string());
        out.push("| --- | --- | --- | --- | --- | --- | --- |".to_string());
        for task in &tasks {
            out.push(task_row(task, events));
        }
    }

    out.push(String::new());
    out.push("## Screenshots".to_string());
    out.push(String::new());
    let screenshots = screenshot_lines(&tasks);
    if screenshots.is_empty() {
        out.push("none".to_string());
    } else {
        out.extend(screenshots);
    }

    out.push(String::new());
    out.push("## Protected paths".to_string());
    out.push(String::new());
    out.push(shprd_core::gate::protected_line(protected).unwrap_or_else(|| "none".to_string()));

    out.push(String::new());
    out.push("## Dropped".to_string());
    out.push(String::new());
    let dropped = dropped_lines(&tasks);
    if dropped.is_empty() {
        out.push("none".to_string());
    } else {
        out.extend(dropped);
    }

    out.push(String::new());
    out.push("## Gates".to_string());
    out.push(String::new());
    let mut gates = Vec::new();
    for task in &tasks {
        gates.extend(gate_lines(task));
    }
    if gates.is_empty() {
        out.push("none".to_string());
    } else {
        out.extend(gates);
    }

    out.push(String::new());
    out.push("## Full gate".to_string());
    out.push(String::new());
    let full_gates = full_gate_lines(events);
    if full_gates.is_empty() {
        out.push("none".to_string());
    } else {
        out.extend(full_gates);
    }

    out.push(String::new());
    out.push("## Overrides".to_string());
    out.push(String::new());
    let overrides = override_lines(state);
    if overrides.is_empty() {
        out.push("none".to_string());
    } else {
        out.extend(overrides);
    }

    out.push(String::new());
    out.push("## Escalations".to_string());
    out.push(String::new());
    out.push(format!("count: {}", state.escalations.len()));
    if state.escalations.is_empty() {
        out.push("none".to_string());
    } else {
        for escalation in state.escalations.iter() {
            out.push(format!("- {}", cell(&escalation.body)));
        }
    }
    out.join("\n")
}

/// One bullet per task that handed in screenshots: the names of its image
/// proofs, so the person checks them here when a text-only reviewer could not.
fn screenshot_lines(tasks: &[&Task]) -> Vec<String> {
    let mut lines = Vec::new();
    for task in tasks {
        let Some(report) = task.latest_attempt().and_then(|a| a.report.as_ref()) else {
            continue;
        };
        let names: Vec<String> = report
            .proofs
            .iter()
            .filter(|proof| shprd_core::event::is_image_proof(proof))
            .map(|proof| format!("`{}`", cell(proof)))
            .collect();
        if !names.is_empty() {
            lines.push(format!("- {}: {}", task.id, names.join(", ")));
        }
    }
    lines
}

/// One bullet per landed task: its one-line summary, how its review went, and
/// the failure a person accepted anyway, when one was.
fn summary_lines(tasks: &[&Task]) -> Vec<String> {
    let mut lines = Vec::new();
    for task in tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Integrated)
    {
        let summary = task
            .latest_attempt()
            .and_then(|attempt| attempt.report.as_ref())
            .map(|report| report.summary.trim())
            .filter(|text| !text.is_empty())
            .unwrap_or("no summary");
        lines.push(format!(
            "- {}: {} ({})",
            task.id,
            cell(summary),
            cell(&task.title)
        ));
        lines.push(format!("  - {}", review_outcome(task)));
        if let Some(accepted) = accepted_anyway(task) {
            lines.push(format!("  - Accept anyway: {}", cell(&accepted)));
        }
    }
    lines
}

/// How `task`'s review went, in one line.
fn review_outcome(task: &Task) -> String {
    match review_gap(task) {
        None => review_passed_line(&reviewers_of([task])),
        Some(gap) => {
            let prefix = format!("{}: ", task.id);
            let why = gap.strip_prefix(&prefix).unwrap_or(&gap);
            format!("Review: {}", cell(why))
        }
    }
}

/// The failure a person took as it is on `task`'s newest attempt, with the
/// reason they gave; `None` when nobody did.
fn accepted_anyway(task: &Task) -> Option<String> {
    if !shprd_core::rules::accepted_after_failure(task) {
        return None;
    }
    let failed = task
        .latest_attempt()?
        .gates
        .iter()
        .rfind(|gate| !gate.passed)?
        .gate
        .clone();
    let reason = task
        .overrides
        .iter()
        .rev()
        .find(|record| record.rule == shprd_core::rules::INTEGRATE_AFTER_FAILED_GATE)
        .map(|record| record.reason.trim().to_string())
        .filter(|reason| !reason.is_empty())
        .unwrap_or_else(|| "no reason given".to_string());
    Some(format!("`{failed}` failed; {reason}"))
}

/// The review marker of the run's pull request: the passed line only when every
/// landed task has an independent, passing review, else the degraded line
/// followed by one line per task that made it degraded.
pub fn run_review_marker(landed: &[&Task]) -> String {
    let gaps: Vec<String> = landed.iter().filter_map(|task| review_gap(task)).collect();
    if gaps.is_empty() {
        return review_passed_line(&reviewers_of(landed.iter().copied()));
    }
    let mut marker = String::from(REVIEW_DEGRADED);
    for gap in gaps {
        marker.push_str("\n- ");
        marker.push_str(&gap);
    }
    marker
}

/// The Markdown body of the run's pull request as it is pushed: the run's
/// facts, the review marker, the attribution.
///
/// The CLI's `land` verb and the service's tick both compose it here, so the
/// body a person read through one path is the one the other refreshes.
pub fn run_pr_body(state: &RunState, events: &[Event], protected: &[String]) -> String {
    let landed: Vec<&Task> = state
        .tasks
        .values()
        .map(|task| &**task)
        .filter(|task| task.status == TaskStatus::Integrated)
        .collect();
    let mut body = pr_body_flagged(state, events, protected);
    if !body.ends_with('\n') {
        body.push('\n');
    }
    body.push('\n');
    body.push_str(&run_review_marker(&landed));
    body.push('\n');
    body.push('\n');
    body.push_str(&attribution(
        &workers_of(landed.iter().copied()),
        &reviewers_of(landed.iter().copied()),
    ));
    body.push('\n');
    body
}

/// The start of the review line a pull-request body carries when its review
/// was independent: `Review: passed by <reviewer program>, a different vendor`.
///
/// It is the same wording the run-level body uses, so a reader of either pull
/// request reads one claim about the review.
pub const REVIEW_PASSED: &str = "Review: passed by";

/// The review line a body carries when no independent review backs it.
pub const REVIEW_DEGRADED: &str = "Review: same vendor (cross-vendor review off)";

/// The program part of an agent string: `codex/gpt-5` is `codex`.
fn program_of(agent: &str) -> &str {
    agent.split('/').next().unwrap_or(agent)
}

/// The program that wrote the review verdict `task`'s latest attempt passed on.
pub fn passing_reviewer(task: &Task) -> Option<String> {
    let attempt = task.latest_attempt()?;
    let source = attempt
        .gates
        .iter()
        .rev()
        .find(|gate| gate.gate == REVIEW_GATE)?
        .source
        .as_ref()?;
    Some(program_of(&source.reviewer).to_string())
}

/// The review line for a body: `Review: passed by <programs>, a different
/// vendor` when `reviewers` is not empty, else the degraded line.
pub fn review_passed_line(reviewers: &[String]) -> String {
    format!(
        "{REVIEW_PASSED} {}, a different vendor",
        reviewers.join(", ")
    )
}

/// The credit line every generated pull request ends with: shprd, and the
/// programs that did the work when the log knows them.
pub fn attribution(workers: &[String], reviewers: &[String]) -> String {
    let mut line = String::from("Opened by shprd");
    let mut parts = Vec::new();
    if !workers.is_empty() {
        parts.push(format!("worker: {}", workers.join(", ")));
    }
    if !reviewers.is_empty() {
        parts.push(format!("reviewer: {}", reviewers.join(", ")));
    }
    if !parts.is_empty() {
        line.push_str(" · ");
        line.push_str(&parts.join(", "));
    }
    line
}

/// The programs of `tasks`' latest attempts, each once, in order.
pub fn workers_of<'a>(tasks: impl IntoIterator<Item = &'a Task>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for task in tasks {
        if let Some(attempt) = task.latest_attempt() {
            let program = program_of(&attempt.agent).to_string();
            if !program.is_empty() && !out.contains(&program) {
                out.push(program);
            }
        }
    }
    out
}

/// The review programs behind `tasks`' passing verdicts, each once, in order.
pub fn reviewers_of<'a>(tasks: impl IntoIterator<Item = &'a Task>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for reviewer in tasks.into_iter().filter_map(passing_reviewer) {
        if !out.contains(&reviewer) {
            out.push(reviewer);
        }
    }
    out
}

/// Why `task`'s latest attempt lacks an independent, passing review, or `None`
/// when it has one: a review that was not degraded, no human override of the
/// review gate, and a passed `review` gate that carries its reviewer's
/// provenance.
pub fn review_gap(task: &Task) -> Option<String> {
    let Some(attempt) = task.latest_attempt() else {
        return Some(format!("{}: no attempt to review", task.id));
    };
    if attempt.reviews.is_empty() {
        return Some(format!(
            "{}: no review was requested for attempt {}",
            task.id, attempt.n
        ));
    }
    // The request the passing verdict answers decides: an earlier undegraded
    // request that ran out proves nothing about a verdict a same-vendor
    // reviewer wrote (a person released it, which is not independence).
    let answered = attempt
        .gates
        .iter()
        .rev()
        .find(|gate| gate.gate == REVIEW_GATE)
        .and_then(|gate| gate.source.as_ref())
        .and_then(|source| {
            attempt
                .reviews
                .iter()
                .find(|review| review.seq == source.request_seq)
        });
    if let Some(review) = answered.filter(|review| review.degraded) {
        return Some(format!(
            "{}: the review that passed attempt {} was degraded ({})",
            task.id, attempt.n, review.reviewer
        ));
    }
    if !attempt.reviews.iter().any(|review| !review.degraded) {
        let reviewers: Vec<&str> = attempt
            .reviews
            .iter()
            .map(|review| review.reviewer.as_str())
            .collect();
        return Some(format!(
            "{}: every review requested for attempt {} was degraded ({})",
            task.id,
            attempt.n,
            reviewers.join(", ")
        ));
    }
    // A human who overrode the review gate took the decision themselves: that
    // is not a cross-vendor review, and the body has to say so.
    if let Some(record) = task
        .overrides
        .iter()
        .rev()
        .find(|record| record.rule == REVIEW_GATE)
    {
        return Some(format!(
            "{}: the review gate was overridden ({})",
            task.id, record.reason
        ));
    }
    match attempt
        .gates
        .iter()
        .rev()
        .find(|gate| gate.gate == REVIEW_GATE)
    {
        // A pass with no provenance proves only that something recorded a
        // pass: no reviewer wrote the findings it names.
        Some(gate) if gate.passed && gate.source.is_none() => Some(format!(
            "{}: review verdict has no reviewer provenance",
            task.id
        )),
        Some(gate) if gate.passed => None,
        _ => Some(format!(
            "{}: attempt {} has no passed review gate",
            task.id, attempt.n
        )),
    }
}

/// The review marker for one task's body: the passed line only when
/// [`review_gap`] finds nothing, else the degraded line and the reason.
pub fn review_marker(task: &Task) -> String {
    match review_gap(task) {
        None => review_passed_line(&reviewers_of([task])),
        Some(gap) => format!("{REVIEW_DEGRADED}\n- {gap}"),
    }
}

/// The Markdown body of one task's own pull request, as it is pushed: the
/// task's facts, the review line, the attribution.
///
/// The review marker states the task's real review outcome ([`review_marker`]):
/// a task that landed with review off, after an accepted failure or after a
/// degraded review says so and why.
///
/// It lives here rather than in the binary so the service's tick and the CLI's
/// `land` verb compose one body, byte for byte: a body a reviewer read through
/// one path is the body the other refreshes.
pub fn task_pr_body_marked(task: &Task) -> String {
    task_pr_body_flagged(task, &[])
}

/// [`task_pr_body_marked`] with the protected paths the task's diff touches
/// that it did not declare: one `Touches protected paths: …` line under the
/// summary, so the person accepting the pull request sees it.
pub fn task_pr_body_flagged(task: &Task, protected: &[String]) -> String {
    let mut body = task_pr_body(task);
    if let Some(line) = shprd_core::gate::protected_line(protected) {
        body = match body.split_once("\n## Task\n") {
            Some((head, tail)) => format!("{head}\n{line}\n\n## Task\n{tail}"),
            None => format!("{body}\n\n{line}"),
        };
    }
    if !body.ends_with('\n') {
        body.push('\n');
    }
    body.push('\n');
    body.push_str(&review_marker(task));
    body.push('\n');
    body.push('\n');
    body.push_str(&attribution(&workers_of([task]), &reviewers_of([task])));
    body.push('\n');
    body
}

/// The Markdown body of one task's own pull request.
///
/// Adapted from Shepherdr's per-task body (MIT): the task's ref, what its
/// hand-in said, and the facts a reviewer checks it against. Shepherdr's
/// `## Details` and `## Proof` have no shprd equivalent yet, so the sections
/// are the task's acceptance and scope, the tests it reported, and its gates.
/// The brief is left out on purpose, as Shepherdr leaves it out: it stays with
/// the task.
///
/// Every line is a fact the folded task holds, so the body needs no log of its
/// own: what a review reads here is what the task's attempts recorded.
pub fn task_pr_body(task: &Task) -> String {
    let mut out: Vec<String> = Vec::new();
    out.push(format!("Task: {}", task.id));
    out.push(String::new());

    out.push("## Summary".to_string());
    out.push(String::new());
    let attempt = task.latest_attempt();
    let report = attempt.and_then(|attempt| attempt.report.as_ref());
    match report {
        Some(report) if !report.summary.trim().is_empty() => {
            out.push(cell(report.summary.trim()));
        }
        _ => out.push("none".to_string()),
    }

    out.push(String::new());
    out.push("## Task".to_string());
    out.push(String::new());
    out.push("| id | title | agent | model | branch | commit |".to_string());
    out.push("| --- | --- | --- | --- | --- | --- |".to_string());
    out.push(task_detail_row(task));

    out.push(String::new());
    out.push("## Gates".to_string());
    out.push(String::new());
    let gates = gate_lines(task);
    if gates.is_empty() {
        out.push("none".to_string());
    } else {
        out.extend(gates);
    }

    out.push(String::new());
    out.push("## Tests".to_string());
    out.push(String::new());
    push_bullets(
        &mut out,
        report.map(|report| &report.tests[..]).unwrap_or(&[]),
    );

    out.push(String::new());
    out.push("## Acceptance".to_string());
    out.push(String::new());
    push_bullets(&mut out, &task.acceptance);

    out.push(String::new());
    out.push("## Scope".to_string());
    out.push(String::new());
    push_bullets(&mut out, &task.scope);

    out.join("\n")
}

/// One task row for the per-task body: what it is, who ran it, where its work is.
fn task_detail_row(task: &Task) -> String {
    let attempt = task.latest_attempt();
    let report = attempt.and_then(|attempt| attempt.report.as_ref());
    let cells = [
        task.id.clone(),
        task.title.clone(),
        attempt
            .map(|attempt| attempt.agent.clone())
            .unwrap_or_default(),
        attempt
            .and_then(|attempt| attempt.model.clone())
            .unwrap_or_default(),
        attempt
            .map(|attempt| attempt.branch.clone())
            .unwrap_or_default(),
        report
            .and_then(|report| report.commit.clone())
            .unwrap_or_default(),
    ];
    let rendered: Vec<String> = cells.iter().map(|text| blank_as_dash(text)).collect();
    format!("| {} |", rendered.join(" | "))
}

/// One bullet per entry, or `none` when there are none.
fn push_bullets(out: &mut Vec<String>, entries: &[String]) {
    if entries.is_empty() {
        out.push("none".to_string());
        return;
    }
    for entry in entries {
        out.push(format!("- {}", cell(entry)));
    }
}

/// One line per dropped task: which task, and why it is not in the work.
///
/// The reason is the whole point of the section. A reader comparing the plan
/// with the pull request sees what is missing, and this says who decided that
/// and why, instead of leaving them to guess from an absent row.
fn dropped_lines(tasks: &[&Task]) -> Vec<String> {
    tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Dropped)
        .map(|task| {
            format!(
                "- {}: {}",
                task.id,
                cell(task.dropped_reason.as_deref().unwrap_or("dropped"))
            )
        })
        .collect()
}

/// One table row: the task, who ran it, what landed, what it ran, what it read.
fn task_row(task: &Task, events: &[Event]) -> String {
    let attempt = task.latest_attempt();
    let commits = integrated_commits(task.id.as_str(), events);
    let report = attempt.and_then(|attempt| attempt.report.as_ref());
    let cells = [
        task.id.clone(),
        task.title.clone(),
        attempt
            .map(|attempt| attempt.agent.clone())
            .unwrap_or_default(),
        attempt
            .and_then(|attempt| attempt.model.clone())
            .unwrap_or_default(),
        commits,
        report
            .map(|report| report.tests.join("; "))
            .unwrap_or_default(),
        report
            .map(|report| report.skills_used.join(", "))
            .unwrap_or_default(),
    ];
    let rendered: Vec<String> = cells.iter().map(|text| blank_as_dash(text)).collect();
    format!("| {} |", rendered.join(" | "))
}

/// The commits the `Integrated` event for `id` recorded, joined for a cell.
fn integrated_commits(id: &str, events: &[Event]) -> String {
    let mut commits: Vec<&str> = Vec::new();
    for event in events {
        if let EventKind::Integrated {
            task,
            commits: landed,
        } = &event.kind
            && task == id
        {
            commits.extend(landed.iter().map(String::as_str));
        }
    }
    commits.join(", ")
}

/// Every gate run on every attempt of `task`, each with its findings.
///
/// Attempts are listed in the order they ran, so a retry shows both the gate
/// that failed and the one that passed: `- <task> a<n> <gate>: pass|fail`,
/// with each finding indented beneath it.
fn gate_lines(task: &Task) -> Vec<String> {
    let mut lines = Vec::new();
    for attempt in &task.attempts {
        for gate in &attempt.gates {
            let verdict = if gate.passed { "pass" } else { "fail" };
            lines.push(format!(
                "- {} a{} `{}`: {verdict}",
                task.id, attempt.n, gate.gate
            ));
            for finding in &gate.findings {
                lines.push(format!(
                    "  - {}: {}",
                    severity_word(finding.severity),
                    cell(finding_text(finding))
                ));
            }
        }
        // A check the worker ran that failed no worse than on the base is
        // labelled by the engine; say so here.
        if let Some(report) = &attempt.report {
            for check in &report.checks {
                if let Some(label) = &check.pre_existing {
                    lines.push(format!(
                        "- {} a{} `{}`: fails no worse than the base, {}",
                        task.id,
                        attempt.n,
                        check.gate,
                        cell(label)
                    ));
                }
            }
        }
    }
    lines
}

/// Every override the state holds, as `task rule reason` (run-wide ones say
/// so), oldest first.
///
/// Task overrides are read off each task and run-wide ones off the run, then
/// merged by event sequence so the body lists them in the order they happened.
fn override_lines(state: &RunState) -> Vec<String> {
    let mut records: Vec<(u64, &str, &OverrideRecord)> = Vec::new();
    for task in state.tasks.values() {
        for record in &task.overrides {
            records.push((record.seq, task.id.as_str(), record));
        }
    }
    for record in &state.run_overrides {
        records.push((record.seq, "run-wide", record));
    }
    records.sort_by_key(|(seq, _, _)| *seq);
    records
        .into_iter()
        .map(|(_, task, record)| format!("- {task} `{}`: {}", record.rule, cell(&record.reason)))
        .collect()
}

/// The word printed for a finding's severity.
fn severity_word(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => "critical",
        Severity::Major => "major",
        Severity::Minor => "minor",
        Severity::Trivial => "trivial",
    }
}

/// A finding's title, falling back to its detail when the title is empty.
fn finding_text(finding: &Finding) -> &str {
    if finding.title.trim().is_empty() {
        &finding.detail
    } else {
        &finding.title
    }
}

/// Every run-wide gate in the log: its head, its verdict, and each step.
///
/// A gate is one event, so this needs no task and no state: the log is the
/// whole fact. Steps are listed in the order they ran, which is the order that
/// stopped at the first failure.
fn full_gate_lines(events: &[Event]) -> Vec<String> {
    let mut lines = Vec::new();
    for event in events {
        let EventKind::FullGate {
            head,
            passed,
            steps,
        } = &event.kind
        else {
            continue;
        };
        let verdict = if *passed { "passed" } else { "failed" };
        lines.push(format!("- head `{}`: {verdict}", cell(head)));
        for step in steps {
            let mark = if step.exit_code == Some(0) {
                "✓"
            } else {
                "✗"
            };
            let seconds = step.duration_ms / 1000;
            lines.push(format!(
                "  - {mark} `{}` ({seconds}s, exit {})",
                cell(&step.command),
                match step.exit_code {
                    Some(code) => code.to_string(),
                    None => "none".to_string(),
                }
            ));
        }
    }
    lines
}

/// A Markdown table cell: pipes and newlines would break the row.
fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// An empty cell reads as `-`, so a reader can tell it apart from a blank.
fn blank_as_dash(text: &str) -> String {
    if text.trim().is_empty() {
        "-".to_string()
    } else {
        cell(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;
    use shprd_core::event::{Actor, GateStep, ReportStatus, ReviewSource};
    use shprd_core::state::RunState;

    /// The body for the fixture log.
    fn fixture_body() -> String {
        pr_body(&fixture::state(), &fixture::events())
    }

    #[test]
    fn task_table_lists_the_facts_of_each_task() {
        let body = fixture_body();
        assert!(
            body.contains(
                "| M1.1 | event log | claude | opus | abc123, def456 | \
                 cargo test -p shprd-core: ok | tdd |"
            ),
            "{body}"
        );
        assert!(
            body.contains(
                "| M1.2 | views | codex | gpt | - | cargo test -p shprd-views: ok | tdd, simplify |"
            ),
            "{body}"
        );
        assert!(
            body.contains("| M1.3 | roster | - | - | - | - | - |"),
            "a task nobody ran is all dashes: {body}"
        );
    }

    #[test]
    fn the_summary_lists_each_landed_task_with_its_review_and_what_was_accepted() {
        let mut state = fixture::state();
        let body = run_pr_body(&state, &fixture::events(), &[]);
        let summary = body.split("## Tasks").next().unwrap_or_default();
        assert!(
            summary.starts_with("## Summary\n\n- M1.1: wrote the log (event log)"),
            "{body}"
        );
        assert!(
            summary.contains("\n  - Review: no review was requested for attempt 1"),
            "{body}"
        );
        assert!(!summary.contains("Accept anyway"), "{body}");
        // A person takes a failed check as it is: the body says so, with why.
        let Some(task) = state.task_mut("M1.1") else {
            panic!("fixture task");
        };
        if let Some(attempt) = task.attempts.last_mut() {
            attempt.gates.push(shprd_core::state::GateResult {
                gate: "tests".into(),
                passed: false,
                findings: Vec::new(),
                source: None,
                seq: 50,
            });
        }
        task.overrides.push(OverrideRecord {
            rule: shprd_core::rules::INTEGRATE_AFTER_FAILED_GATE.into(),
            reason: "flaky on CI".into(),
            attempt: None,
            gate: None,
            seq: 60,
        });
        let body = run_pr_body(&state, &fixture::events(), &[]);
        assert!(
            body.contains("  - Accept anyway: `tests` failed; flaky on CI"),
            "{body}"
        );
    }

    #[test]
    fn a_pre_existing_failure_is_labelled_in_the_body() {
        let mut state = fixture::state();
        let Some(task) = state.task_mut("M1.1") else {
            panic!("fixture task");
        };
        let Some(report) = task
            .attempts
            .iter_mut()
            .find_map(|attempt| attempt.report.as_mut())
        else {
            panic!("fixture report");
        };
        report.checks.push(shprd_core::event::CheckReport {
            gate: "lint".into(),
            command: "npm run lint".into(),
            exit_code: Some(1),
            output_tail: "62 errors".into(),
            pre_existing: Some("pre-existing on base (abc, 62 errors on base; exit 1)".into()),
        });
        let body = task_pr_body(&state.tasks["M1.1"]);
        assert!(body.contains("pre-existing on base"), "{body}");
    }

    #[test]
    fn a_task_body_is_the_task_and_its_facts() {
        let state = fixture::state();
        let task = match state.tasks.get("M1.1") {
            Some(task) => task,
            None => panic!("the fixture has M1.1"),
        };
        let body = task_pr_body(task);
        assert!(body.starts_with("Task: M1.1"), "{body}");
        assert!(
            body.contains("## Summary\n\nwrote the log"),
            "the hand-in's summary is the summary: {body}"
        );
        assert!(
            body.contains("| M1.1 | event log | claude | opus | feature/m1-events | abc123 |"),
            "{body}"
        );
        assert!(body.contains("- M1.1 a1 `review`: pass"), "{body}");
        assert!(
            body.contains("## Tests\n\n- cargo test -p shprd-core: ok"),
            "{body}"
        );
        assert!(body.contains("## Acceptance\n\n- M1.1 is done"), "{body}");
        assert!(
            body.contains("## Scope\n\n- crates/shprd-core"),
            "the scope a reviewer checks the diff against: {body}"
        );
        assert!(
            !body.contains("## Dropped") && !body.contains("## Escalations"),
            "one task's pull request says nothing about the run: {body}"
        );
    }

    #[test]
    fn a_task_nobody_ran_says_none_where_it_has_no_facts() {
        let state = fixture::state();
        let task = match state.tasks.get("M1.3") {
            Some(task) => task,
            None => panic!("the fixture has M1.3"),
        };
        let body = task_pr_body(task);
        assert!(body.contains("## Summary\n\nnone"), "{body}");
        assert!(body.contains("## Gates\n\nnone"), "{body}");
        assert!(body.contains("## Tests\n\nnone"), "{body}");
        assert!(
            body.contains("| M1.3 | roster | - | - | - | - |"),
            "a task with no attempt is all dashes: {body}"
        );
    }

    #[test]
    fn gates_show_their_verdict_and_findings() {
        let body = fixture_body();
        assert!(body.contains("## Gates"), "{body}");
        assert!(body.contains("- M1.1 a1 `review`: pass"), "{body}");
        assert!(body.contains("- M1.2 a1 `clippy`: fail"), "{body}");
        assert!(body.contains("  - major: unwrap used"), "{body}");
    }

    /// One event, stamped `at_ms` from its sequence number.
    fn ev(seq: u64, kind: EventKind) -> Event {
        Event {
            seq,
            at_ms: seq * 1_000,
            actor: Actor::Engine,
            kind,
        }
    }

    /// `T1` reporting attempt `attempt`.
    fn reported(seq: u64, attempt: u32) -> Event {
        ev(
            seq,
            EventKind::Reported {
                task: "T1".to_string(),
                attempt,
                status: ReportStatus::Completed,
                summary: "did it".to_string(),
                tests: vec![],
                checks: Vec::new(),
                changed_paths: vec!["crates/shprd-views/src/pr.rs".to_string()],
                commit: None,
                skills_used: vec![],
                proofs: Vec::new(),
            },
        )
    }

    /// A log where `T1`'s first attempt failed a gate and its retry passed.
    fn retried_events() -> Vec<Event> {
        vec![
            ev(
                1,
                EventKind::RunStarted {
                    run_id: "run-9".to_string(),
                    repo: "/tmp/repo".to_string(),
                    base_branch: "main".to_string(),
                    integration_branch: "integration/m1".to_string(),
                },
            ),
            ev(
                2,
                EventKind::TaskAdded {
                    task: "T1".to_string(),
                    title: "retries".to_string(),
                    scope: vec!["crates/shprd-views".to_string()],
                    acceptance: vec!["T1 is done".to_string()],
                    tags: vec![],
                    skills: vec![],
                    deps: vec![],
                },
            ),
            ev(
                3,
                EventKind::Spawned {
                    task: "T1".to_string(),
                    attempt: 1,
                    agent: "codex".to_string(),
                    model: None,
                    worktree: "/tmp/wt".to_string(),
                    branch: "feature/t1".to_string(),
                },
            ),
            reported(4, 1),
            ev(
                5,
                EventKind::GateFailed {
                    task: "T1".to_string(),
                    attempt: 1,
                    gate: "review".to_string(),
                    findings: vec![Finding {
                        severity: Severity::Major,
                        title: "unwrap used".to_string(),
                        location: None,
                        detail: "replace it".to_string(),
                    }],
                    // No `ReviewRequested` precedes these: the fixture is a log
                    // from before a verdict had to name the request it answers.
                    source: Some(ReviewSource {
                        reviewer: "codex/m1".to_string(),
                        findings_sha256: "ba7816bf8f01cfea".to_string(),
                        request_seq: 0,
                    }),
                },
            ),
            ev(
                6,
                EventKind::Spawned {
                    task: "T1".to_string(),
                    attempt: 2,
                    agent: "codex".to_string(),
                    model: None,
                    worktree: "/tmp/wt".to_string(),
                    branch: "feature/t1".to_string(),
                },
            ),
            reported(7, 2),
            ev(
                8,
                EventKind::GatePassed {
                    task: "T1".to_string(),
                    attempt: 2,
                    gate: "review".to_string(),
                    findings: vec![],
                    // No `ReviewRequested` precedes these: the fixture is a log
                    // from before a verdict had to name the request it answers.
                    source: Some(ReviewSource {
                        reviewer: "codex/m1".to_string(),
                        findings_sha256: "ba7816bf8f01cfea".to_string(),
                        request_seq: 0,
                    }),
                },
            ),
        ]
    }

    #[test]
    fn gates_of_every_attempt_are_listed() {
        let events = retried_events();
        let state = match RunState::fold(&events) {
            Ok(state) => state,
            Err(err) => panic!("the retry log must fold: {err}"),
        };
        let body = pr_body(&state, &events);
        assert!(body.contains("- T1 a1 `review`: fail"), "{body}");
        assert!(body.contains("  - major: unwrap used"), "{body}");
        assert!(body.contains("- T1 a2 `review`: pass"), "{body}");
    }

    #[test]
    fn every_override_in_the_log_is_listed() {
        let body = fixture_body();
        assert!(
            body.contains("- M1.2 `integrate_after_failed_gate`: the finding is cosmetic"),
            "{body}"
        );
        assert!(
            body.contains("- run-wide `no_main_push`: release branch"),
            "{body}"
        );
    }

    #[test]
    fn a_dropped_task_is_listed_with_the_reason_a_human_gave() {
        let mut state = fixture::many_tasks(1);
        match state.task_mut("T00") {
            Some(task) => {
                task.status = TaskStatus::Dropped;
                task.dropped_reason = Some("the human changed their mind".to_string());
            }
            None => panic!("the fixture has T00"),
        }
        let body = pr_body(&state, &[]);
        assert!(
            body.contains("## Dropped\n\n- T00: the human changed their mind"),
            "{body}"
        );
        assert!(
            pr_body(&fixture::many_tasks(1), &[]).contains("## Dropped\n\nnone"),
            "a run that dropped nothing says none"
        );
    }

    #[test]
    fn the_run_body_lists_each_tasks_screenshots() {
        let mut state = fixture::state();
        let none = pr_body(&state, &[]);
        assert!(none.contains("## Screenshots\n\nnone"), "{none}");
        let report = state
            .task_mut("M1.1")
            .and_then(|t| t.attempts.last_mut())
            .and_then(|a| a.report.as_mut());
        match report {
            Some(report) => {
                report.proofs = vec![
                    ".shprd/proof/ui.png".to_string(),
                    ".shprd/proof/run.txt".to_string(),
                ];
            }
            None => panic!("the fixture's M1.1 has a report"),
        }
        let body = pr_body(&state, &[]);
        assert!(
            body.contains("## Screenshots\n\n- M1.1: `.shprd/proof/ui.png`"),
            "{body}"
        );
        assert!(!body.contains("run.txt"), "{body}");
    }

    #[test]
    fn overrides_and_escalations_say_none_when_there_are_none() {
        let state = fixture::many_tasks(1);
        let body = pr_body(&state, &[]);
        assert!(body.contains("## Overrides\n\nnone"), "{body}");
        assert!(body.contains("count: 0"), "{body}");
    }

    #[test]
    fn a_full_gate_lists_every_step_with_its_verdict() {
        let events = vec![ev(
            1,
            EventKind::FullGate {
                head: "abc1234".to_string(),
                passed: false,
                steps: vec![
                    GateStep {
                        command: "cargo fmt --all --check".to_string(),
                        exit_code: Some(0),
                        duration_ms: 1_500,
                        output_tail: String::new(),
                    },
                    GateStep {
                        command: "cargo test --workspace".to_string(),
                        exit_code: Some(101),
                        duration_ms: 60_000,
                        output_tail: "FAILED".to_string(),
                    },
                ],
            },
        )];
        let body = pr_body(&RunState::default(), &events);
        assert!(body.contains("## Full gate"), "{body}");
        assert!(body.contains("- head `abc1234`: failed"), "{body}");
        assert!(
            body.contains("  - ✓ `cargo fmt --all --check` (1s, exit 0)"),
            "{body}"
        );
        assert!(
            body.contains("  - ✗ `cargo test --workspace` (60s, exit 101)"),
            "{body}"
        );
        assert!(
            pr_body(&RunState::default(), &[]).contains("## Full gate\n\nnone"),
            "a run with no full gate says none"
        );
    }

    #[test]
    fn pull_request_events_add_nothing_to_the_body() {
        let events = vec![
            ev(
                1,
                EventKind::PrOpened {
                    number: 7,
                    url: "https://example.invalid/pr/7".to_string(),
                    head: "shprd/r1/int".to_string(),
                },
            ),
            ev(
                2,
                EventKind::PrMerged {
                    number: 7,
                    head: "abc1234".to_string(),
                },
            ),
        ];
        let body = pr_body(&RunState::default(), &events);
        assert_eq!(
            body,
            pr_body(&RunState::default(), &[]),
            "the forge's facts are not the reader's facts: the log is"
        );
        assert!(!body.contains("example.invalid"), "{body}");
        assert!(!body.contains("abc1234"), "{body}");
    }

    #[test]
    fn escalations_show_the_count_and_every_body() {
        let body = fixture_body();
        assert!(body.contains("## Escalations"), "{body}");
        assert!(body.contains("count: 2"), "{body}");
        assert!(
            body.contains("- two gates disagree on the panic policy"),
            "{body}"
        );
    }

    #[test]
    fn a_flagged_task_body_and_run_body_name_the_protected_paths() {
        let state = RunState::default();
        let body = pr_body_flagged(&state, &[], &["AGENTS.md".to_string()]);
        assert!(
            body.contains("## Protected paths\n\nTouches protected paths: AGENTS.md\n"),
            "{body}"
        );
        assert!(pr_body(&state, &[]).contains("## Protected paths\n\nnone\n"));
        let state = fixture::state();
        let task = match state.tasks.get("M1.1") {
            Some(task) => task,
            None => panic!("the fixture has M1.1"),
        };
        let flagged = task_pr_body_flagged(task, &[".agents/x.yaml".to_string()]);
        assert!(
            flagged.contains("Touches protected paths: .agents/x.yaml\n\n## Task\n"),
            "{flagged}"
        );
        assert!(!task_pr_body_marked(task).contains("Touches protected paths"));
    }

    /// NA15: a task with no review says it was not independent, never `passed`.
    #[test]
    fn a_task_body_states_the_real_review_outcome() {
        let events = retried_events();
        let state = match RunState::fold(&events) {
            Ok(state) => state,
            Err(err) => panic!("the log must fold: {err}"),
        };
        let task = &state.tasks["T1"];
        let body = task_pr_body_marked(task);
        assert!(body.contains(REVIEW_DEGRADED), "{body}");
        assert!(!body.contains(REVIEW_PASSED), "{body}");
    }

    /// QA2: an undegraded request that ran out does not make a verdict a
    /// same-vendor reviewer wrote, released by a person, independent.
    #[test]
    fn a_released_degraded_verdict_is_degraded_review_beside_an_earlier_undegraded_request() {
        let mut events = retried_events();
        events.truncate(4); // run, task, spawn, report of attempt 1
        let n = events.len() as u64;
        events.push(ev(
            n + 1,
            EventKind::ReviewRequested {
                task: "T1".to_string(),
                attempt: 1,
                reviewer: "claude/m1".to_string(),
                degraded: false,
                note: None,
                head: None,
            },
        ));
        events.push(ev(
            n + 2,
            EventKind::ReviewRequested {
                task: "T1".to_string(),
                attempt: 1,
                reviewer: "codex/m1".to_string(),
                degraded: true,
                note: None,
                head: None,
            },
        ));
        events.push(ev(
            n + 3,
            EventKind::GatePassed {
                task: "T1".to_string(),
                attempt: 1,
                gate: "review".to_string(),
                findings: vec![],
                source: Some(ReviewSource {
                    reviewer: "codex/m1".to_string(),
                    findings_sha256: "ba7816bf8f01cfea".to_string(),
                    request_seq: n + 2,
                }),
            },
        ));
        let state = match RunState::fold(&events) {
            Ok(state) => state,
            Err(err) => panic!("the log must fold: {err}"),
        };
        let body = task_pr_body_marked(&state.tasks["T1"]);
        assert!(body.contains(REVIEW_DEGRADED), "{body}");
        assert!(!body.contains(REVIEW_PASSED), "{body}");
    }
}
