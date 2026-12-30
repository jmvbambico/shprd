//! `shprd agent review-verdict`: decide a review, then record what follows.
//!
//! The reviewer only describes findings. This verb applies the configured
//! policy in [`shprd_core::gate`] — so the pass/fail call always comes from
//! code — and records either the pass, or the failure plus its consequence. The
//! decision itself is [`gate::decide`], which the service's tick calls too, so a
//! review is decided the same way whoever notices the file.

use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use shprd_core::config::{self, Review};
use shprd_core::event::{Actor, EventKind, Finding};
use shprd_core::gate;
use shprd_core::rules::RuleError;
use shprd_mux::Host;

use crate::cli::ReviewVerdictArgs;
use crate::cmd::{review, spawn};
use crate::ctx::{CliError, Ctx};

/// What a submitted verdict decided, so a caller can say so its own way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// No finding blocked: the review gate passed.
    Passed,
    /// The gate failed and the task goes back for another attempt.
    SentBack {
        /// How many findings blocked.
        blocking: usize,
    },
    /// The gate failed and a human is now asked what to do.
    Escalated {
        /// How many findings blocked.
        blocking: usize,
    },
    /// Another decider recorded this attempt's verdict first.
    ///
    /// The service's own pass and a `shprd watch` can both see a settled
    /// `findings.json` and both decide it; the log under its lock is what tells
    /// the second of them that the review is already decided. That is not a
    /// failure — the run is in exactly the state the caller asked for — so the
    /// caller says so instead of recording the same verdict twice.
    AlreadyDecided,
}

/// Decides the review for one attempt and records the outcome.
pub fn verdict_verb(
    ctx: &Ctx,
    args: &ReviewVerdictArgs,
    home: Option<&Path>,
) -> Result<(), CliError> {
    require_engine(ctx, &args.task)?;
    let mux = spawn::real_mux();
    let outcome = submit_verdict(&mux, ctx, home, &args.task, args.attempt)?;
    match outcome {
        Outcome::Passed => println!("review passed"),
        Outcome::SentBack { blocking } => {
            println!("review failed: {blocking} blocking (send back)")
        }
        Outcome::Escalated { blocking } => {
            println!("review failed: {blocking} blocking (escalated)");
        }
        Outcome::AlreadyDecided => println!("review already decided"),
    }
    Ok(())
}

/// Applies the review policy to the reviewer's packet and records what it
/// decides.
///
/// The reviewer only writes findings; the call to pass or fail is made here, by
/// [`gate`], so a verdict is reproducible from the file alone. The file is the
/// packet's own [`review::findings_path`], never one a caller names: a verdict
/// must come from the reviewer, so the only findings that can decide a review
/// are the ones written into its packet. `home` picks the config the policy
/// comes from, as `--home` does for every other verb. The verdict is also the
/// reviewer's last word: once it is recorded, the reviewer's tab is closed, and
/// `mux` is the host that closes it.
pub fn submit_verdict(
    mux: &dyn Host,
    ctx: &Ctx,
    home: Option<&Path>,
    task: &str,
    attempt: u32,
) -> Result<Outcome, CliError> {
    let home = crate::ctx::resolve_home(home)?;
    let policy = review_policy(ctx, Some(&home))?;
    let findings_path = packet_path(ctx, &home, task, attempt)?;
    let bytes = std::fs::read(&findings_path)
        .with_context(|| format!("reading findings from {}", findings_path.display()))
        .map_err(CliError::Invalid)?;
    let findings = parse_findings(&bytes, &findings_path)?;
    let reviewed = reviewed_task(ctx, task)?;
    // One more round for every card a person answered with "retry", exactly as
    // the service's own pass counts them.
    let policy = Review {
        rounds: gate::allowance(&ctx.state()?, &reviewed, policy.rounds),
        must_fix: policy.must_fix,
    };
    let source = gate::provenance(&reviewed, attempt, &bytes).ok_or_else(|| {
        CliError::Invalid(anyhow!(
            "no review was requested for {task} attempt {attempt}: a verdict needs a reviewer"
        ))
    })?;
    let reviewer = reviewer_of(&reviewed, attempt);
    let decided = gate::decide(&reviewed, attempt, findings, source, policy);
    let escalated = decided
        .events
        .iter()
        .any(|kind| matches!(kind, EventKind::Escalated { .. }));
    // The verdict and its card are one decision, written all or none.
    match record(ctx, decided.events) {
        Ok(()) => {}
        // Another decider got there first: the service's pass, a second
        // watch, or a person. The log is the truth and the review is
        // decided, so this caller has nothing left to record.
        Err(CliError::Refused(RuleError::ReviewAlreadyDecided { .. })) => {
            close_reviewer(mux, ctx, &home, task, attempt);
            drop_proof(ctx, &home, task, attempt);
            return Ok(Outcome::AlreadyDecided);
        }
        Err(err) => return Err(err),
    }
    // The verdict is the review's last word, so the reviewer's tab is done. It
    // is closed before the caller prints anything, so the tab's life is tied to
    // the review and never to what the failure costs.
    close_reviewer(mux, ctx, &home, task, attempt);
    if decided.passed {
        note_unjudged_images(ctx, &home, &reviewed, task, attempt, &reviewer);
        drop_proof(ctx, &home, task, attempt);
        return Ok(Outcome::Passed);
    }
    drop_proof(ctx, &home, task, attempt);
    if escalated {
        Ok(Outcome::Escalated {
            blocking: decided.blocking,
        })
    } else {
        Ok(Outcome::SentBack {
            blocking: decided.blocking,
        })
    }
}

/// Refuses the verb outright for any actor but the engine.
///
/// The rule in [`shprd_core::rules`] refuses the same thing when the event is
/// appended; this says it before a file is read, and names the verb's own
/// escape hatch for a human, so an orchestrator that tries to review itself is
/// told what to do instead of watching a verdict it cannot record.
fn require_engine(ctx: &Ctx, task: &str) -> Result<(), CliError> {
    if matches!(ctx.actor, Actor::Engine) {
        return Ok(());
    }
    Err(CliError::Refused(RuleError::VerdictNotFromReviewer {
        task: task.to_string(),
    }))
}

/// The findings file the reviewer for one attempt wrote.
///
/// It is derived, never passed in: the packet folder names the run, the task and
/// the attempt, and only a reviewer writes inside it.
fn packet_path(ctx: &Ctx, home: &Path, task: &str, attempt: u32) -> Result<PathBuf, CliError> {
    let run = active_run(ctx).ok_or_else(|| {
        CliError::Invalid(anyhow!(
            "no run has started: there is no review packet for {task} attempt {attempt}"
        ))
    })?;
    // Keyed on the repository as well as the run, like the packet itself.
    let layout = crate::ctx::resolve_layout(Some(home), &ctx.root)
        .map_err(|err| CliError::other(anyhow!(err).context("resolving the layout")))?;
    let reviews = layout.reviews_root();
    Ok(review::findings_path(&reviews, &run, task, attempt))
}

/// Closes the reviewer's tab for one attempt, once its verdict is recorded.
///
/// A close the host refuses is warned about, never fatal: the verdict the run
/// waits for is already in the log, and failing here would tell the caller the
/// review decided nothing. A run that has already finished has no reviewer left
/// to stop.
fn close_reviewer(mux: &dyn Host, ctx: &Ctx, home: &Path, task: &str, attempt: u32) {
    let Some(run) = active_run(ctx) else {
        return;
    };
    let briefs = crate::ctx::resolve_layout(Some(home), &ctx.root)
        .map(|layout| layout.briefs_dir())
        .unwrap_or_else(|_| home.join(".shprd").join("briefs"));
    if let Err(err) = review::close_reviewer(mux, &briefs, &run, task, attempt) {
        eprintln!("warning: {err}");
    }
    // The reviewer's disposable copy of the code goes with its tab.
    let reviews = crate::ctx::resolve_layout(Some(home), &ctx.root)
        .map(|layout| layout.reviews_root())
        .unwrap_or_else(|_| home.join(".shprd").join("reviews"));
    review::discard_copy(
        &ctx.root,
        &review::packet_dir(&reviews, &run, task, attempt),
    );
    clear_reviewer_history(ctx, home, &run, task, attempt);
}

/// Deletes the packet's `proof/` copies once the verdict is recorded (the
/// findings, contract and diff stay). Runs after the unjudged-image note, which
/// reads them.
fn drop_proof(ctx: &Ctx, home: &Path, task: &str, attempt: u32) {
    let Some(run) = active_run(ctx) else {
        return;
    };
    let reviews = crate::ctx::resolve_layout(Some(home), &ctx.root)
        .map(|layout| layout.reviews_root())
        .unwrap_or_else(|_| home.join(".shprd").join("reviews"));
    review::discard_proof(&review::packet_dir(&reviews, &run, task, attempt));
}

/// Deletes the session history the agent programs kept for one reviewer
/// attempt's folders, when `tasks.clear_history` is on.
///
/// A record written a moment ago is left (the reviewer may still be writing its
/// last lines); the service's next pass deletes it once it is quiet. Failures are
/// warned about, never fatal: the verdict is already recorded.
fn clear_reviewer_history(ctx: &Ctx, home: &Path, run: &str, task: &str, attempt: u32) {
    let on = shprd_core::settings::Loaded::read(home, Some(&ctx.root))
        .map(|loaded| loaded.resolve(None).tasks().clear_history)
        .unwrap_or(true);
    if !on {
        return;
    }
    let Some(history) = crate::cmd::tick::harness_history(home) else {
        return;
    };
    let Ok(layout) = crate::ctx::resolve_layout(Some(home), &ctx.root) else {
        return;
    };
    let Ok(repo_name) = crate::cmd::land::repo_name(ctx) else {
        return;
    };
    let folders: Vec<(Option<String>, PathBuf)> =
        shprd_git::history::review_folders(&layout, &repo_name, run, task, attempt)
            .into_iter()
            .map(|folder| (Some(task.to_string()), folder))
            .collect();
    for cleared in history.clear(&layout, &repo_name, &folders).cleared {
        match (&cleared.result, cleared.event()) {
            (Ok(()), Some(event)) => {
                if let Err(err) = ctx.commit_batch(vec![event]) {
                    eprintln!("warning: recording a history deletion failed: {err}");
                }
            }
            (Err(err), _) => eprintln!(
                "warning: {}: could not delete: {err}",
                cleared.found.describe()
            ),
            _ => {}
        }
    }
}

/// The run in flight's id, whether or not it has finished: a verdict for a
/// finished run still names the run whose records hold the reviewer's tab.
fn active_run(ctx: &Ctx) -> Option<String> {
    ctx.state().ok()?.run.as_ref().map(|run| run.run_id.clone())
}

/// The review policy in force: the global file, then the repo override.
fn review_policy(ctx: &Ctx, home: Option<&Path>) -> Result<Review, CliError> {
    let home = crate::ctx::resolve_home(home)?;
    let global = home.join(".config").join("shprd").join("config.toml");
    let repo = ctx.root.join(".shprd").join("config.toml");
    let loaded = config::load(Some(&global), Some(&repo))
        .map_err(|err| CliError::other(anyhow!(err).context("loading the shprd config")))?;
    Ok(loaded.review)
}

/// Reads the JSON array of findings the reviewer reported.
///
/// Unreadable or invalid findings are the caller's mistake, so they exit 2 as
/// a rule refusal does, naming the file.
pub(crate) fn read_findings(path: &Path) -> Result<Vec<Finding>, CliError> {
    shprd_core::review::read_findings(path)
        .map_err(|err| CliError::Invalid(anyhow!(err).context("reading the findings")))
}

/// Parses the findings the reviewer reported, in either shape the schema allows
/// (a bare array, or an object with `findings` and `decisions`): the same parser
/// the service's own verdict step uses.
fn parse_findings(bytes: &[u8], path: &Path) -> Result<Vec<Finding>, CliError> {
    shprd_core::review::parse_findings(bytes, path)
        .map_err(|err| CliError::Invalid(anyhow!(err).context("parsing the findings")))
}

/// The folded task, or an error naming the id when the plan has no such task.
fn reviewed_task(ctx: &Ctx, id: &str) -> Result<shprd_core::state::Task, CliError> {
    let state = ctx.state()?;
    state
        .tasks
        .get(id)
        .map(|task| (**task).clone())
        .ok_or_else(|| CliError::Invalid(anyhow!("no such task: {id}")))
}

/// Appends events as one batch, then rewrites the dagr document, warning on
/// a failed rewrite.
fn record(ctx: &Ctx, kinds: Vec<EventKind>) -> Result<(), CliError> {
    ctx.commit_batch(kinds)?;
    if !ctx.no_dagr
        && let Err(err) = crate::cmd::dagr::sync(ctx)
    {
        eprintln!("warning: dagr sync failed: {err}");
    }
    Ok(())
}

/// The agent string that reviews `attempt`, or empty when none is recorded.
fn reviewer_of(task: &shprd_core::state::Task, attempt: u32) -> String {
    task.attempts
        .iter()
        .find(|a| a.n == attempt)
        .and_then(|a| a.reviews.last())
        .map(|review| review.reviewer.to_string())
        .unwrap_or_default()
}

/// File names in a packet's `proof/` folder that are images.
fn image_proofs(packet: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(packet.join("proof")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_image(name))
        .collect();
    names.sort();
    names
}

/// Whether a file name is an image by its extension.
fn is_image(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff"]
        .iter()
        .any(|ext| lower.ends_with(&format!(".{ext}")))
}

/// The acceptance lines a reviewer could not judge, because image proof sits in
/// its packet and its model cannot read images.
///
/// Empty when there is no image proof, the model reads images, or nothing says
/// it cannot (an unknown model is never guessed blind). Otherwise every line
/// is listed: the packet cannot say which line a picture was proof for, and a
/// line left off the list would read as judged.
pub fn unjudged_lines(
    acceptance: &[String],
    images: &[String],
    reads_images: Option<bool>,
) -> Vec<String> {
    if images.is_empty() || reads_images != Some(false) {
        return Vec::new();
    }
    acceptance.to_vec()
}

/// Whether the reviewer (`program:model`, or a bare model) reads images: the
/// program's catalog column first, the name table after (NA24), the same rule
/// the review used to decide what to withhold.
fn reviewer_reads_images(reviewer: &str, home: &Path) -> Option<bool> {
    let (program, model) = reviewer.split_once(':').unwrap_or(("", reviewer));
    let data = crate::ctx::resolve_data_dir();
    let catalog = data
        .harness_specs()
        .ok()
        .and_then(|specs| specs.into_iter().find(|spec| spec.id == program))
        .and_then(|spec| {
            let path_env = std::env::var("PATH").unwrap_or_default();
            data.catalog(
                &spec,
                &path_env,
                Some(home),
                std::time::Duration::from_secs(5),
            )
        });
    review::reviewer_reads_images(catalog.as_ref(), model)
}

/// Records, as a card on the task, that the review was degraded by image proof
/// its reviewer cannot read, listing what is still the person's to look at.
fn note_unjudged_images(
    ctx: &Ctx,
    home: &Path,
    task: &shprd_core::state::Task,
    id: &str,
    attempt: u32,
    reviewer: &str,
) {
    let Some(run) = active_run(ctx) else {
        return;
    };
    let reviews = crate::ctx::resolve_layout(Some(home), &ctx.root)
        .map(|layout| layout.reviews_root())
        .unwrap_or_else(|_| home.join(".shprd").join("reviews"));
    let packet = review::packet_dir(&reviews, &run, id, attempt);
    let images = image_proofs(&packet);
    let reads = if images.is_empty() {
        None
    } else {
        reviewer_reads_images(reviewer, home)
    };
    let lines = unjudged_lines(&task.acceptance, &images, reads);
    if lines.is_empty() {
        return;
    }
    let body = format!(
        "ready to land, review degraded: {reviewer} cannot read the image proof, so these acceptance lines are unjudged and yours to check: {}",
        lines.join("; ")
    );
    let kind = EventKind::Escalated {
        task: Some(id.to_string()),
        body,
        default_action: "land on the review as it stands".to_string(),
    };
    if let Err(err) = record(ctx, vec![kind]) {
        eprintln!("warning: could not record the degraded review: {err}");
    }
}

/// The text every crash card for one reviewer tab begins with, so a pass that
/// sees the card already in the log does not raise it twice.
pub fn reviewer_crash_marker(task: &str, attempt: u32, tab: &str) -> String {
    format!(
        "{}{task} attempt {attempt} (tab {tab}), retry?",
        shprd_core::review::REVIEWER_CRASH_PREFIX
    )
}

/// Records that a reviewer ended without writing findings, as a card asking
/// whether to retry, with the last lines of its output. The card is the
/// recorded event of the reviewer's exit.
pub fn record_reviewer_crash(
    ctx: &Ctx,
    task: &str,
    attempt: u32,
    tab: &str,
    output: &str,
) -> Result<(), CliError> {
    let lines: Vec<&str> = output.lines().collect();
    let tail = lines[lines.len().saturating_sub(10)..].join("\n");
    record(
        ctx,
        vec![EventKind::Escalated {
            task: Some(task.to_string()),
            body: format!(
                "{} Last output:\n{tail}",
                reviewer_crash_marker(task, attempt, tab)
            ),
            default_action: "wait for the person".to_string(),
        }],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acc() -> Vec<String> {
        vec!["the page shows a button".into(), "tests pass".into()]
    }

    #[test]
    fn blind_reviewer_with_image_proof_leaves_lines_unjudged() {
        let got = unjudged_lines(&acc(), &["a.png".into()], Some(false));
        assert_eq!(
            got,
            acc(),
            "every line is unjudged: the picture's line is unknown"
        );
    }

    #[test]
    fn no_image_or_sighted_or_unknown_reviewer_judges_everything() {
        assert!(unjudged_lines(&acc(), &[], Some(false)).is_empty());
        assert!(unjudged_lines(&acc(), &["a.png".into()], Some(true)).is_empty());
        assert!(unjudged_lines(&acc(), &["a.png".into()], None).is_empty());
    }

    #[test]
    fn images_are_told_by_extension() {
        assert!(is_image("Shot.PNG"));
        assert!(is_image("a.bmp") && is_image("a.TIFF"));
        assert!(!is_image("out.txt"));
    }
}
