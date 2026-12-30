//! `shprd agent review`: hand a finished task's diff to a cross-vendor reviewer.
//!
//! A reviewer never gets a worktree. It gets one folder holding everything it may
//! read: the diff against the branch's merge base with the integration branch, the
//! contract the attempt was written against, and the schema its findings must
//! match. [`review`] takes the [`Host`](shprd_mux::Host) as a parameter, the way
//! [`spawn`] does, so a test drives a fake host and nothing here reads the
//! environment or starts a process of its own.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::anyhow;
use serde_json::{Value, json};
use shprd_agents::env::{EnvContext, LaunchEnv, Role as EnvRole, launch_env};
use shprd_agents::families::{Families, agent_vendor};
use shprd_agents::models::AgentRef;
use shprd_agents::spec::{BlockingPrompt, HarnessSpec, Values, render_args};
use shprd_core::ask::AskId;
use shprd_core::event::{EventKind, ReportStatus, TaskId};
use shprd_core::gate::REVIEW_GATE;
use shprd_core::settings::{ResolvedRole, Source, Sourced, WorkerLine};
use shprd_core::state::{AskRecord, Attempt, Task, TaskStatus};
use shprd_git::git::Git;
use shprd_mux::Host;

use crate::cli::ReviewArgs;
use crate::cmd::deliver;
use crate::cmd::spawn::{self, Program, SpawnEnv};
use crate::ctx::{CliError, Ctx};

/// The label a review carries when it is not cross-vendor, in the brief and on
/// the pull request.
pub const DEGRADED_LABEL: &str = "degraded-review";

/// How long a review waits before offering a lost brief a second time.
///
/// A CLI that has just started can miss its first prompt while the host has not
/// detected it as an agent yet, so one retry after a few seconds is worth making.
/// A reviewer that is genuinely stuck still warns and escalates once, just later.
const BRIEF_RETRY_WAIT: Duration = Duration::from_secs(3);

/// Everything [`review`] needs from the caller's environment.
///
/// It is plain data plus the run log, so a test builds one without touching a
/// real home directory, a real config file or a real CLI.
pub struct ReviewEnv<'a> {
    /// The spawn environment: the log, the layout, the briefs dir, the run, the
    /// integration branch, the harness specs and the base environment.
    pub spawn: SpawnEnv<'a>,
    /// Where review packets are written: `<home>/.shprd/reviews`.
    pub reviews_dir: PathBuf,
    /// The `roles.reviewer` row the settings resolve: the agent a review runs
    /// on, or a role that names no program yet.
    pub reviewer: ReviewerRole,
    /// How long to wait before retrying a brief the reviewer did not take.
    ///
    /// It is data rather than a constant so a test can set it to
    /// [`Duration::ZERO`] and still exercise the retry: the wait is production's
    /// patience, not the retry rule.
    pub brief_retry_wait: Duration,
}

impl ReviewEnv<'_> {
    /// Builds the environment from the process environment, the settings and the
    /// run log.
    pub fn build<'a>(ctx: &'a Ctx, home: Option<&Path>) -> Result<ReviewEnv<'a>, CliError> {
        let home = crate::ctx::resolve_home(home)?;
        let spawn = spawn::build_env(ctx, Some(&home))?;
        // The reviewer is the `roles.reviewer` row, resolved the way every other
        // setting is: the person's settings file, then their old `config.toml`,
        // then this repository's committed file. A reviewer named the pre-M9 way
        // therefore still resolves, with the legacy layer as its source.
        let resolved = spawn.settings.resolve(None);
        let mut reviewer = resolved
            .role(REVIEWER_ROLE)
            .map(|role| ReviewerRole::resolved(&role))
            .unwrap_or_default();
        // The rule is read here, on every review, from the same settings layer
        // the validation reads, so turning it off takes effect on the next one.
        reviewer.same_vendor_ok = !resolved.cross_vendor();
        if reviewer.agent().is_none() {
            // A repository's own `.shprd/config.toml` predates the settings model
            // and is not a settings layer, so its `[roster] reviewer` is the last
            // fallback: a repository that named its reviewer the old way keeps it.
            let global = home.join(".config").join("shprd").join("config.toml");
            let repo_config = ctx.root.join(".shprd").join("config.toml");
            let config = shprd_core::config::load(Some(&global), Some(&repo_config))
                .map_err(|err| CliError::other(anyhow!(err).context("loading the shprd config")))?;
            if let Some(written) = config.roster.reviewer.as_deref() {
                let effort = config.roster.effort.get(written).map(String::as_str);
                let same_vendor_ok = reviewer.same_vendor_ok;
                reviewer = ReviewerRole::written(written, effort);
                reviewer.same_vendor_ok = same_vendor_ok;
            }
        }
        // A program the run recorded as out of quota is skipped for as long as
        // the CLI said it would be (or the bounded cooldown the switch chose).
        let now_ms = shprd_core::log::Clock::now_ms(&shprd_core::log::SystemClock);
        if let Ok(state) = spawn.ctx.state() {
            reviewer.dry = dry_programs(&state, now_ms);
        }
        // Keyed on the repository as well as the run: one service serves
        // several, and two of them can both hold a run whose reviewer writes
        // findings into the same packet name.
        let layout = shprd_git::worktree::Layout::from_settings(&home, &ctx.root);
        Ok(ReviewEnv {
            spawn,
            reviews_dir: real_dir(&layout.reviews_root()),
            reviewer,
            brief_retry_wait: BRIEF_RETRY_WAIT,
        })
    }
}

/// The programs `state` has as dry at `now_ms`: dry, and not past the time
/// they were expected back.
pub fn dry_programs(state: &shprd_core::state::RunState, now_ms: u64) -> Vec<DryProgram> {
    state
        .agents
        .iter()
        .filter(|(_, info)| info.dry && info.dry_until_ms.is_none_or(|until| until > now_ms))
        .map(|(agent, info)| DryProgram {
            agent: agent.clone(),
            reason: info.dry_reason.clone().unwrap_or_default(),
            until_ms: info.dry_until_ms,
        })
        .collect()
}

/// `dir` with its symlinks resolved, or `dir` itself when it cannot be.
///
/// A packet's path is handed to a reviewer that reads it from inside a sandbox,
/// and Codex's refuses a path that goes through a symlink (macOS's `/tmp` and
/// `/var` are both links), so the folder is named by where it really is.
pub(crate) fn real_dir(dir: &Path) -> PathBuf {
    dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
}

/// What the caller asked for.
#[derive(Debug, Clone)]
pub struct ReviewRequest {
    /// The task whose latest attempt is reviewed.
    pub task: String,
    /// Review even when the reviewer shares the author's vendor.
    pub degraded: bool,
    /// Restart a review that is already requested and not yet decided.
    pub again: bool,
    /// Set when the engine itself starts the review again because the last
    /// run failed: what it does, and the reason the log records.
    pub recovery: Option<(shprd_core::review::Recovery, String)>,
}

/// What a review did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewReport {
    /// The task that was reviewed.
    pub task: String,
    /// The attempt that was reviewed.
    pub attempt: u32,
    /// The program the reviewer runs.
    pub agent: String,
    /// The model it runs, when one was chosen.
    pub model: Option<String>,
    /// Whether the review is cross-vendor or degraded.
    pub degraded: bool,
    /// The folder the reviewer reads and writes in.
    pub dir: PathBuf,
    /// The brief file the reviewer was pointed at.
    pub brief: PathBuf,
    /// The title of the tab the reviewer runs in.
    pub tab: String,
}

/// Where a review packet lives: `<reviews>/<run>/<task>-a<attempt>/`.
pub fn packet_dir(reviews: &Path, run: &str, task: &str, attempt: u32) -> PathBuf {
    shprd_core::review::packet_dir(reviews, run, task, attempt)
}

/// The file a reviewer writes its findings to, inside its packet folder.
///
/// It is the one file read back out of a packet: the watchdog watches it, so a
/// finished review is picked up without the reviewer running any command.
pub fn findings_path(reviews: &Path, run: &str, task: &str, attempt: u32) -> PathBuf {
    shprd_core::review::findings_path(reviews, run, task, attempt)
}

/// Where a reviewer's brief lives: `<briefs>/<run>/<task>-a<attempt>-review.md`.
///
/// The `-review` suffix keeps it clear of the worker's own brief for the same
/// attempt, which sits beside it.
pub fn brief_path(briefs: &Path, run: &str, task: &str, attempt: u32) -> PathBuf {
    briefs
        .join(run)
        .join(format!("{task}-a{attempt}-review.md"))
}

/// Where an attempt records the tab its reviewer opened:
/// `<briefs>/<run>/<task>-a<attempt>-review.tab`.
pub fn tab_record_path(briefs: &Path, run: &str, task: &str, attempt: u32) -> PathBuf {
    briefs
        .join(run)
        .join(format!("{task}-a{attempt}{}", spawn::REVIEW_TAB_SUFFIX))
}

/// Closes the reviewer tab an attempt's review left open.
///
/// The record the review wrote is the only thing that names the tab, so a
/// missing record means there is nothing to close. A host that no longer knows
/// the tab counts as closed: that is the state the caller wanted anyway, the
/// way [`handoff`](super::handoff) treats a vanished old tab.
pub fn close_reviewer(
    mux: &dyn Host,
    briefs: &Path,
    run: &str,
    task: &str,
    attempt: u32,
) -> Result<(), CliError> {
    // A reviewer that never opened a tab is a review that never got that far:
    // no record is nothing to close, not a failure.
    spawn::close_recorded(
        mux,
        "reviewer's",
        &tab_record_path(briefs, run, task, attempt),
    )
}

/// What a `contract.md` says, as data, so the rendering is testable on its own.
pub struct ContractInput<'a> {
    /// The task that was attempted.
    pub task: &'a Task,
    /// Every ask the run folded, from which this attempt's own are picked.
    ///
    /// The fold keeps one record per ask, task-wide, so the attempt whose spawn
    /// came before a card and whose report came after is the attempt that
    /// raised it. An attempt built by hand, with no `spawn_seq`, gets every ask
    /// the task raised: there is nothing to tell them apart by, and showing too
    /// much is never what hides an acceptance criterion.
    pub asks: &'a [(TaskId, AskId, AskRecord)],
    /// The proof files copied into the packet, as `(path the worker named,
    /// path inside the packet)`. A proof the worker named that is not here
    /// could not be copied, and the contract says so.
    pub proof_copies: &'a [(String, Option<String>)],
    /// The image proofs the packet leaves out because the reviewer's model
    /// cannot read images. The contract names them so the reviewer says which
    /// acceptance lines it could not judge.
    pub withheld_images: &'a [String],
    /// The protected paths the attempt's real diff touches that the task did
    /// not declare ([`shprd_git::changed::protected_touches`]). Flagged for the
    /// reviewer, never refused.
    pub protected: &'a [String],
    /// Set when this attempt redoes one a person already decided on and only
    /// the change beyond conflict resolution is under review: the head the
    /// person decided on. The contract says the diff is that delta alone.
    pub delta_since: Option<&'a str>,
    /// The branch `diff.patch` is counted against (from its merge base with the
    /// task's branch): the one the task lands into. The contract names it.
    pub diff_base: Option<&'a str>,
}

/// Renders the contract a reviewer checks the diff against.
///
/// It carries what the diff cannot say: what the task was for, what "done"
/// meant, where it was expected to work, what it asked the person and
/// what they answered, and what the agent claimed — including where its
/// proof is. An acceptance criterion that says "ask first, then use the answer"
/// is unverifiable from a diff alone, so the asks belong in the packet rather
/// than only in the agent's summary.
pub fn render_contract(input: &ContractInput<'_>) -> String {
    let task = input.task;
    let mut out = String::new();
    out.push_str(&format!("# {} {}\n\n", task.id, task.title));
    let attempt = task.attempts.last();
    if let Some(attempt) = attempt {
        out.push_str(&format!(
            "attempt {}, agent `{}`{}, branch `{}`\n\n",
            attempt.n,
            attempt.agent,
            match attempt.model.as_deref() {
                Some(model) => format!(" ({model})"),
                None => String::new(),
            },
            attempt.branch
        ));
    }
    if let Some(base) = input.diff_base {
        out.push_str(&format!(
            "## What the diff is counted against\n\n\
             `diff.patch` runs from the merge base of this task's branch with `{base}`, the \
             branch the task lands into, so it holds this task's own work and nothing other \
             tasks landed there.\n\n"
        ));
    }
    if let Some(accepted) = input.delta_since {
        out.push_str(&format!(
            "## Only the change since the person's decision is under review\n\n\
             An earlier attempt of this task was decided on by the person at `{accepted}`; \
             it was redone only because it clashed with work that landed since. `diff.patch` \
             is what the redo changed beyond merging the base and resolving the conflicts. \
             Only a problem in that change is a finding: do not review the earlier work again.\n\n"
        ));
    }
    out.push_str(&earlier_round_section(task));
    out.push_str("## Acceptance criteria\n\n");
    for item in &task.acceptance {
        out.push_str(&format!("- {item}\n"));
    }
    out.push_str("\n## Where the task was expected to work (a hint, not a limit)\n\n");
    for path in &task.scope {
        out.push_str(&format!("- {path}\n"));
    }
    out.push_str(
        "\nA change elsewhere is fine when the task needs it: judge whether each change serves \
         the task, and name one it did not need in a finding.\n",
    );
    if let Some(line) = shprd_core::gate::protected_line(input.protected) {
        out.push_str(&format!(
            "\n{line}. The task did not name them: say in a finding whether it needed them.\n"
        ));
    }
    out.push_str(&asks_section(&task.id, attempt, input.asks));
    out.push_str("\n## What the agent reported\n\n");
    let report = attempt.and_then(|attempt| attempt.report.as_ref());
    let Some(report) = report else {
        out.push_str("- no report\n");
        return out;
    };
    out.push_str(&format!("- summary: {}\n", report.summary));
    out.push_str(&listed("tests", &report.tests));
    out.push_str(&checks_section(&report.checks));
    out.push_str(&listed("changed paths", &report.changed_paths));
    out.push_str(&listed("proof", &report.proofs));
    out.push_str(&proof_section(input.proof_copies));
    out.push_str(&withheld_section(input.withheld_images));
    if let Some(commit) = &report.commit {
        out.push_str(&format!("- commit: {commit}\n"));
    }
    out
}

/// The folder inside a packet that holds the disposable copy of the code.
pub const COPY_DIR: &str = "worktree";

/// The findings a later round checks, as a list, or nothing in a first round.
///
/// A round after a failed review does not re-review the change: it checks that
/// each earlier finding was fixed, and accepts a new finding only when it is
/// `critical` and carries proof.
fn earlier_findings_list(task: &Task) -> String {
    let earlier = shprd_core::gate::earlier_findings(task);
    if earlier.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for finding in &earlier {
        out.push_str(&format!(
            "- [{:?}] {}{}: {}\n",
            finding.severity,
            finding.title,
            finding
                .location
                .as_deref()
                .map(|at| format!(" ({at})"))
                .unwrap_or_default(),
            finding.detail.replace('\n', " ")
        ));
    }
    out
}

/// The contract's section for a round after a failed review; empty in round 1.
fn earlier_round_section(task: &Task) -> String {
    let list = earlier_findings_list(task);
    if list.is_empty() {
        return String::new();
    }
    format!(
        "## This is a later round: check only these\n\n\
         An earlier review failed on the findings below. Check whether each one is fixed in \
         `diff.patch`, and report each that is not. Report a new finding only when it is \
         `critical` and carries proof (a reproduction or test output); do not re-review the \
         rest of the change.\n\n{list}\n"
    )
}

/// Makes the disposable copy of the code a reviewer may build and run:
/// `<packet>/worktree`, a detached checkout of `head`.
///
/// It is a git worktree of the repository, so it costs no clone, and
/// [`discard_copy`] removes it when the review ends. Whatever the reviewer
/// changes in it stays in it: the task's branch is not checked out there.
pub fn make_copy(repo: &Path, packet: &Path, head: &str) -> Result<PathBuf, CliError> {
    let copy = packet.join(COPY_DIR);
    // A copy left by an earlier review of this attempt is not this review's.
    discard_copy(repo, packet);
    let path = copy
        .to_str()
        .ok_or_else(|| CliError::other(anyhow!("the review copy path is not UTF-8")))?;
    Git::new(repo)
        .run(&["worktree", "add", "--detach", "--force", path, head])
        .map_err(|err| {
            CliError::other(anyhow!(err).context(format!("making the review copy at {path}")))
        })?;
    Ok(copy)
}

/// Starts the review copy's build from the task's own build folder, so the
/// reviewer's `cargo build` reuses the dependencies and rebuilds only the
/// task's crates (see [`shprd_git::build_cache::seed_review_copy`]). The output
/// lives in the copy, so [`discard_copy`] removes it with the copy. Nothing
/// to seed from, or no clone support, leaves the build empty.
fn seed_copy_build(env: &ReviewEnv<'_>, task: &Task, copy: &Path) {
    let setting = env.spawn.settings.resolve(None).tasks().build_cache;
    let cargo = shprd_git::build_cache::variables(&setting, copy)
        .iter()
        .any(|var| var == "CARGO_TARGET_DIR");
    if !cargo {
        return;
    }
    let source = shprd_git::build_cache::task_build_dir(
        &env.spawn.layout,
        &env.spawn.repo_name,
        &env.spawn.run,
        &task.id,
        "cargo_target_dir",
    );
    shprd_git::build_cache::seed_review_copy(&source, copy);
}

/// Throws the disposable copy of a packet away, and everything the reviewer did
/// in it. Nothing to throw away is fine.
pub fn discard_copy(repo: &Path, packet: &Path) {
    let copy = packet.join(COPY_DIR);
    if !copy.exists() {
        return;
    }
    if let Some(path) = copy.to_str() {
        let _ = Git::new(repo).run(&["worktree", "remove", "--force", path]);
    }
    if copy.exists() {
        let _ = std::fs::remove_dir_all(&copy);
    }
    let _ = Git::new(repo).run(&["worktree", "prune"]);
}

/// Removes a packet's `proof/` copies once its verdict is recorded.
///
/// Only the small files the board reads (findings, contract, diff) stay. A
/// folder that is gone is fine; a link is never followed.
pub fn discard_proof(packet: &Path) {
    let proof = packet.join("proof");
    if std::fs::symlink_metadata(&proof).is_ok_and(|meta| meta.is_dir()) {
        let _ = std::fs::remove_dir_all(&proof);
    }
}

/// The checks the hand-in named: gate, command, exit code and, when one was
/// given, the output tail in a fenced block.
///
/// The reviewer judges "gates not named" from this list, so every check of the
/// attempt's hand-in appears here, not only a count of them.
fn checks_section(checks: &[shprd_core::event::CheckReport]) -> String {
    let mut out = String::from("- checks:\n");
    if checks.is_empty() {
        out.push_str("  - none claimed\n");
    }
    for check in checks {
        let outcome = match check.exit_code {
            Some(code) => format!("exited {code}"),
            None => "killed by timeout (no exit code)".to_string(),
        };
        out.push_str(&format!(
            "  - {}: `{}` {outcome}\n",
            check.gate, check.command
        ));
        let tail = check.output_tail.trim_end();
        if !tail.is_empty() {
            out.push_str("    ```\n");
            for line in tail.lines() {
                out.push_str(&format!("    {line}\n"));
            }
            out.push_str("    ```\n");
        }
    }
    out
}

/// Where each proof the worker named sits in the packet, or that it is missing.
///
/// Empty when the worker named none: the "proof" list above already says so.
fn proof_section(copies: &[(String, Option<String>)]) -> String {
    if copies.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n## Proof files in this packet\n\n");
    for (named, copy) in copies {
        match copy {
            Some(copy) => out.push_str(&format!("- `{named}` is at `{copy}`\n")),
            None => out.push_str(&format!(
                "- `{named}` could not be copied into the packet: {}`{named}`\n",
                "it is missing, not under the worktree's proof/ or .shprd/proof/ folder, not an image (png, jpg, jpeg, gif, webp) or .md/.txt file, or too large: "
            )),
        }
    }
    out
}

/// What the task's card says when the reviewer's model cannot see the
/// screenshots the worker named.
const IMAGES_WITHHELD_NOTE: &str = shprd_core::review::SCREENSHOTS_UNSEEN_NOTE;

/// Whether a proof path names an image by its extension.
fn is_image_path(path: &str) -> bool {
    shprd_core::event::is_image_proof(path)
}

/// Whether `model` reads images: the program's own catalog column first (pi's
/// `images`), the name table when the catalog has none (NA24).
pub(crate) fn reviewer_reads_images(
    catalog: Option<&shprd_agents::models::Catalog>,
    model: &str,
) -> Option<bool> {
    match catalog {
        Some(catalog) => catalog.reads_images(model),
        None => shprd_agents::detect::model_reads_images(model),
    }
}

/// The image proofs among `proofs` a reviewer on `model` cannot see: all of
/// them when the model is known not to read images, none otherwise (an unknown
/// model is never guessed blind).
fn withheld_images(
    proofs: &[String],
    model: Option<&str>,
    catalog: Option<&shprd_agents::models::Catalog>,
) -> Vec<String> {
    let blind = model
        .map(|model| reviewer_reads_images(catalog, model) == Some(false))
        .unwrap_or(false);
    if !blind {
        return Vec::new();
    }
    proofs
        .iter()
        .filter(|proof| is_image_path(proof))
        .cloned()
        .collect()
}

/// The contract's note on the screenshots the reviewer cannot see.
fn withheld_section(withheld: &[String]) -> String {
    if withheld.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n## Screenshots you cannot see\n\nYour model does not read images, so these proof \
         images are not in the packet. They were named, so the proof is present: that is not a \
         finding, and neither is your not seeing them. Do not judge a claim that rests only on \
         them and raise no finding for it; the screenshots exist under these names and the person \
         checks them on the run's pull request, whose body lists them, and the verdict \
         records that no reviewer saw them. A proof that is missing altogether is still \
         a finding:\n\n",
    );
    for name in withheld {
        out.push_str(&format!("- `{name}`\n"));
    }
    out
}

/// The most a single proof file may weigh to be copied into a packet.
///
/// A full-window retina screenshot is commonly 3 to 8 MB: the hand-in accepts
/// one up to [`shprd_core::event::PROOF_MAX_BYTES`], and a picture is copied
/// downscaled so the reviewer still reads it.
const PROOF_COPY_LIMIT: u64 = shprd_core::event::PROOF_MAX_BYTES;

/// The longest side a proof image is downscaled to, in pixels: a window at
/// retina resolution reads at this size, and the copy stays a few hundred KB.
const PROOF_IMAGE_SIDE: u32 = 1600;

/// Where a named proof file really is, when it is one a packet can carry: inside
/// the worktree, a regular file, within the size limit and a readable kind.
fn resolve_proof(worktree: &Path, root: &Path, named: &str) -> Option<PathBuf> {
    let path = Path::new(named);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        worktree.join(path)
    };
    absolute
        .canonicalize()
        .ok()
        .filter(|real| real.starts_with(root))
        .filter(|real| {
            std::fs::metadata(real)
                .map(|meta| meta.is_file() && meta.len() <= PROOF_COPY_LIMIT)
                .unwrap_or(false)
        })
        .filter(|real| shprd_core::event::is_packet_proof(real.strip_prefix(root).unwrap_or(real)))
        // The hand-in refuses these, but a log may hold an older one: a proof
        // the reader cannot open is not copied at all.
        .filter(|real| shprd_core::event::is_proof_file(&real.display().to_string()))
}

/// Copies the proof files an attempt named from its worktree into
/// `<packet>/proof/`, and returns where each one went.
///
/// Proof is usually left untracked (`.shprd/proof/…`), so the diff never holds
/// it and a reviewer reading only the packet could not check a claim about it.
/// A path that resolves outside the worktree, a missing file, a directory and a
/// file over [`PROOF_COPY_LIMIT`] are reported as not copied rather than
/// failing the review. The folder is rebuilt each time so a re-run does not
/// keep a stale proof.
fn copy_proofs(worktree: &Path, proofs: &[String], packet: &Path) -> Vec<(String, Option<String>)> {
    let target = packet.join("proof");
    let _ = std::fs::remove_dir_all(&target);
    if proofs.is_empty() {
        return Vec::new();
    }
    let root = real_dir(worktree);
    let mut out = Vec::new();
    for (index, named) in proofs.iter().enumerate() {
        let copied = resolve_proof(worktree, &root, named).and_then(|real| {
            let name = real.file_name()?.to_string_lossy().into_owned();
            std::fs::create_dir_all(&target).ok()?;
            let relative = format!("proof/{index}-{name}");
            let into = packet.join(&relative);
            // An image is copied downscaled: a full-window screenshot is
            // megabytes and a reader only needs to recognise what it shows.
            // A copy still over the limit is made again at half the side.
            let mut side = PROOF_IMAGE_SIDE;
            let mut written = false;
            loop {
                if write_smaller(&real, &into, side).is_err() {
                    break;
                }
                written = true;
                let heavy = std::fs::metadata(&into)
                    .map(|meta| meta.len() > shprd_core::event::PROOF_COPY_MAX_BYTES)
                    .unwrap_or(false);
                if !heavy || side <= 400 {
                    break;
                }
                side /= 2;
            }
            if written {
                return Some(relative);
            }
            std::fs::copy(&real, &into).ok()?;
            Some(relative)
        });
        out.push((named.clone(), copied));
    }
    out
}

/// Writes a downscaled copy of the image at `from` to `into`.
///
/// Only when `from` really is an image this build can decode and it is larger
/// than [`PROOF_IMAGE_SIDE`]: a small screenshot is copied as it is. A file that
/// will not decode — an SVG, a truncated PNG — is an error here and the caller
/// falls back to a plain copy.
fn write_smaller(from: &Path, into: &Path, side: u32) -> Result<(), image::ImageError> {
    let image = image::open(from)?;
    let (width, height) = (image.width(), image.height());
    let longest = width.max(height);
    let copy = if longest <= side {
        image
    } else {
        let scale = f64::from(side) / f64::from(longest);
        let to = (
            (f64::from(width) * scale).round().max(1.0) as u32,
            (f64::from(height) * scale).round().max(1.0) as u32,
        );
        image::DynamicImage::ImageRgba8(image::imageops::resize(
            &image,
            to.0,
            to.1,
            image::imageops::FilterType::Lanczos3,
        ))
    };
    // A format the reviewer's own viewer opens: the extension the worker named
    // decides it, and anything else is a PNG.
    let name = into
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match name.as_str() {
        "jpg" | "jpeg" => copy.save_with_format(into, image::ImageFormat::Jpeg),
        "gif" | "webp" | "bmp" => copy.save_with_format(into, image::ImageFormat::Png),
        _ => copy.save_with_format(into, image::ImageFormat::Png),
    }
}

/// Whether an ask is a scope card an older build raised (a refused hand-in or a
/// scope widening) rather than one the worker raised itself.
fn engine_card(record: &AskRecord) -> bool {
    shprd_core::ask::is_scope_card(&record.id)
}

/// One ask as the contract lists it: text, options and the answer.
fn push_ask(out: &mut String, record: &AskRecord) {
    out.push_str(&format!(
        "- {} `{}`: {}\n",
        record.kind.word(),
        record.id,
        record.text
    ));
    out.push_str(&format!(
        "  - options: {}\n",
        if record.options.is_empty() {
            "none".to_owned()
        } else {
            record.options.join(", ")
        }
    ));
    out.push_str(&format!(
        "  - answer: {}\n",
        match &record.answer {
            Some(answer) => answer.text.as_str(),
            None => "unanswered",
        }
    ));
}

/// The asks of the task, in three groups: the worker's own asks in this
/// attempt, the worker's asks in earlier attempts (their answers still stand),
/// and the cards the engine raised, listed apart.
///
/// The first section is written even when the attempt asked nothing: a
/// reviewer reading "none" knows a criterion about asking was never met, while
/// a missing section reads like a packet that lost something. An ask answered
/// in an earlier attempt is shown too, so a later attempt is never judged for
/// "never asking" when the person already answered.
fn asks_section(
    task: &str,
    attempt: Option<&Attempt>,
    asks: &[(TaskId, AskId, AskRecord)],
) -> String {
    let mut records: Vec<&AskRecord> = asks
        .iter()
        .filter(|(owner, _, _)| owner == task)
        .map(|(_, _, record)| record)
        .collect();
    records.sort_by_key(|record| record.raised_seq);
    let worker = records.iter().copied().filter(|r| !engine_card(r));
    let (this, earlier): (Vec<&AskRecord>, Vec<&AskRecord>) =
        worker.partition(|record| raised_in(attempt, record));
    // An earlier ask still standing is one the person answered.
    let earlier: Vec<&AskRecord> = earlier
        .into_iter()
        .filter(|record| record.answer.is_some())
        .collect();
    let cards: Vec<&AskRecord> = records.iter().copied().filter(|r| engine_card(r)).collect();
    let mut out = String::from("\n## Asks raised during this attempt\n\n");
    if this.is_empty() {
        out.push_str("- none: this attempt asked the person nothing\n");
    }
    for record in this {
        push_ask(&mut out, record);
    }
    if !earlier.is_empty() {
        out.push_str("\n## Asks raised in earlier attempts (their answers still stand)\n\n");
        for record in earlier {
            push_ask(&mut out, record);
        }
    }
    if !cards.is_empty() {
        out.push_str("\n## Cards the engine raised (not the worker's own asks)\n\n");
        for record in cards {
            push_ask(&mut out, record);
        }
    }
    out
}

/// Whether `record` was raised while `attempt` was the live one.
///
/// The attempt's spawn came first and its report came after, so an ask raised
/// in that window belongs to this attempt. Without a recorded spawn — an
/// attempt a test built, or one folded from a log written before the field
/// existed — every ask counts, because a packet that shows too much is
/// never the one that hides a criterion.
fn raised_in(attempt: Option<&Attempt>, record: &AskRecord) -> bool {
    let Some(attempt) = attempt else {
        return true;
    };
    let Some(spawn) = attempt.spawn_seq else {
        return true;
    };
    record.raised_seq > spawn
}

/// One reported list, saying so plainly when the agent claimed none.
fn listed(name: &str, items: &[String]) -> String {
    let mut out = format!("- {name}:\n");
    if items.is_empty() {
        out.push_str("  - none claimed\n");
    }
    for item in items {
        out.push_str(&format!("  - {item}\n"));
    }
    out
}

/// The JSON Schema a `findings.json` must match.
///
/// It describes exactly what [`shprd_core::event::Finding`] deserializes, so
/// findings that satisfy the schema are findings a gate can read unchanged. An
/// empty array is valid: a review that found nothing is a passing review. The
/// object `{findings, decisions}` is valid too: decisions are the worker's
/// disclosed choices, kept apart from the defects.
pub fn findings_schema() -> Value {
    shprd_core::review::report_schema()
}

/// The head the attempt before a clash had passing review on, when the newest
/// attempt is a redo made only because that attempt clashed at landing.
fn reviewed_head_before_clash(task: &shprd_core::state::Task) -> Option<String> {
    let [.., prev, current] = task.attempts.as_slice() else {
        return None;
    };
    if current.n <= prev.n {
        return None;
    }
    let last_failed = prev.gates.iter().rfind(|gate| !gate.passed)?;
    if last_failed.gate != shprd_core::rules::LANDING_CONFLICT_GATE {
        return None;
    }
    let reviewed = prev
        .gates
        .iter()
        .any(|gate| gate.gate == "review" && gate.passed);
    if !reviewed {
        return None;
    }
    let request = prev.reviews.last()?;
    request.head.clone().or_else(|| {
        prev.report
            .as_ref()
            .and_then(|report| report.commit.clone())
    })
}

/// The diff between `branch` and its merge base with `base`, run in `repo`.
///
/// The merge base is what makes the packet the task's own change: diffing
/// against the integration branch's tip would show every other task that landed
/// since this one forked. It is taken against the freshest of the local base
/// and `origin/<base>` (fetched first), so a landing merged on the forge, which
/// moves only the remote ref, is not read as the task's work.
///
/// The task's declared scope is a hint, not a limit: a diff that leaves it is
/// reviewed like any other, and the reviewer judges whether each change serves
/// the task.
///
/// It returns the diff and the commit it ends at: the branch is resolved to
/// one commit first and the diff is taken up to that commit, so the head a
/// review request records is exactly what the reviewer was shown, even if the
/// branch moves while the packet is written.
fn diff_against_merge_base(
    repo: &Path,
    base: &str,
    branch: &str,
) -> Result<(String, String), CliError> {
    let git = Git::new(repo);
    let head = git
        .rev_parse(&format!("{branch}^{{commit}}"))
        .map_err(|err| CliError::other(anyhow!(err).context(format!("resolving {branch}"))))?;
    // The merge base is found by the branch's name: its reflog is how a branch
    // already merged somewhere finds where it was cut.
    let merge_base = shprd_git::sync::attempt_base(&git, base, branch, true).map_err(|err| {
        CliError::other(anyhow!(err).context(format!("finding where {branch} forked from {base}")))
    })?;
    let diff = git
        .run(&["diff", &format!("{merge_base}..{head}")])
        .map_err(|err| {
            CliError::other(anyhow!(err).context(format!("diffing {branch} against {base}")))
        })?;
    Ok((diff, head))
}

/// The branch `branch` lands into: its open pull request's base when it has
/// one, otherwise the run's landing target ([`shprd_core::state::RunInfo::review_base`]),
/// and the spawn's base only when the log holds no run.
fn landing_target_for(env: &ReviewEnv<'_>, branch: &str) -> Result<String, CliError> {
    let git = shprd_git::git::Git::new(&env.spawn.ctx.root);
    let local = crate::cmd::land::local_landing(&git);
    let state = env.spawn.ctx.state()?;
    let run_target = state.run.as_ref().map_or_else(
        || env.spawn.base_branch.clone(),
        |run| run.review_base(local).to_string(),
    );
    if local {
        // No forge, so no pull request to ask.
        return Ok(run_target);
    }
    let gh_user = crate::cmd::land::gh_user(&env.spawn.home, &env.spawn.ctx.root);
    match crate::cmd::land::forge(&env.spawn.ctx.root, &gh_user) {
        Ok(forge) => Ok(shprd_git::changed::landing_target(
            forge.as_ref(),
            branch,
            &run_target,
        )),
        Err(_) => Ok(run_target),
    }
}

/// Writes the packet a reviewer reads, and returns its folder.
///
/// The attempt's branch is read from the log, never from the filesystem, so the
/// packet describes what the run recorded rather than whatever a checkout
/// happens to hold. Every file is overwritten, so re-running a review on one
/// attempt refreshes the packet instead of appending to it.
fn write_packet(
    env: &ReviewEnv<'_>,
    task: &Task,
    attempt: &Attempt,
    withheld: &[String],
) -> Result<(PathBuf, String), CliError> {
    let dir = packet_dir(&env.reviews_dir, &env.spawn.run, &task.id, attempt.n);
    // The diff is read before the packet's folder exists: a review that cannot
    // read it leaves nothing behind.
    // Counted against the branch the task lands into: its open pull request's
    // base, else the run's landing target, else the run's recorded base.
    let target = landing_target_for(env, &attempt.branch)?;
    let (mut diff, head) = diff_against_merge_base(&env.spawn.ctx.root, &target, &attempt.branch)?;
    // The clash redo's delta reads the same base.
    let review_base = target.clone();
    // A redo of an attempt a person decided on, made only because it clashed,
    // is judged on what it changed beyond resolving the clash: the person's
    // decision stands for the rest. A delta git cannot compute is a full review.
    // A clash redo of an attempt whose review passed is judged the same way:
    // the reviewed head stands, only the resolution is under review.
    let decided_head = shprd_core::rules::carried_decision(task)
        .map(|decision| decision.head)
        .or_else(|| reviewed_head_before_clash(task))
        // A clash the attempt's own worker resolved in its session: the review
        // before it stands, the resolution is what is read.
        .or_else(|| {
            attempt
                .clash_fix
                .as_ref()
                .and_then(|fix| fix.reviewed_head.clone())
        });
    let mut delta_since = None;
    if let Some(accepted) = &decided_head
        && let Ok(Some(delta)) = shprd_git::changed::beyond_conflict_resolution(
            &env.spawn.ctx.root,
            &review_base,
            accepted,
            &head,
        )
    {
        diff = delta;
        delta_since = Some(accepted.clone());
    }
    std::fs::create_dir_all(&dir).map_err(|err| {
        CliError::other(anyhow!(err).context(format!("creating {}", dir.display())))
    })?;
    write_file(&dir.join("diff.patch"), &diff)?;
    // The protected flag reads the same real diff, against the current base. A
    // flag git could not compute is left off: the person still sees the diff.
    let protected = shprd_git::changed::protected_touches(
        &env.spawn.ctx.root,
        env.spawn.ctx.home.as_deref(),
        &target,
        &attempt.branch,
        &task.scope,
    )
    .unwrap_or_default();
    // The attempt's own asks come from the fold, which is the only place an
    // answer is recorded: the reviewer reads the same answer the worker did.
    let state = env.spawn.ctx.state()?;
    let asks: Vec<(TaskId, AskId, AskRecord)> = state
        .asks
        .iter()
        .filter(|((ask_task, _), _)| *ask_task == task.id)
        .map(|((ask_task, ask), record)| (ask_task.clone(), ask.clone(), record.clone()))
        .collect();
    let proof_copies = match attempt.report.as_ref() {
        Some(report) => {
            let sent: Vec<String> = report
                .proofs
                .iter()
                .filter(|proof| !withheld.contains(proof))
                .cloned()
                .collect();
            copy_proofs(Path::new(&attempt.worktree), &sent, &dir)
        }
        None => Vec::new(),
    };
    write_file(
        &dir.join("contract.md"),
        &render_contract(&ContractInput {
            task,
            asks: &asks,
            proof_copies: &proof_copies,
            withheld_images: withheld,
            protected: &protected,
            delta_since: delta_since.as_deref(),
            diff_base: Some(&target),
        }),
    )?;
    write_file(&dir.join("findings.schema.json"), &schema_text()?)?;
    Ok((dir, head))
}

/// The findings schema, rendered as the file's text.
fn schema_text() -> Result<String, CliError> {
    let text = serde_json::to_string_pretty(&findings_schema())
        .map_err(|err| CliError::other(anyhow!(err).context("rendering the findings schema")))?;
    Ok(format!("{text}\n"))
}

/// Writes one packet file, so its name and its failure context sit together.
fn write_file(path: &Path, text: &str) -> Result<(), CliError> {
    std::fs::write(path, text)
        .map_err(|err| CliError::other(anyhow!(err).context(format!("writing {}", path.display()))))
}

/// The attempt a review may look at, or the refusal saying why not.
///
/// Only a task whose latest attempt reported completion is reviewable: a blocked
/// or failed attempt has no finished work to review, and reviewing an older
/// attempt would review work the run has already moved past.
fn reviewed_attempt(task: &Task) -> Result<&Attempt, CliError> {
    if task.status != TaskStatus::Reported {
        return Err(CliError::Invalid(anyhow!(
            "task {:?} is {status:?}, not Reported: a review needs a completed report",
            task.id,
            status = task.status
        )));
    }
    let attempt = task
        .attempts
        .last()
        .ok_or_else(|| CliError::Invalid(anyhow!("task {:?} has no attempt to review", task.id)))?;
    match attempt.report.as_ref() {
        Some(report) if report.status == ReportStatus::Completed => Ok(attempt),
        Some(report) => Err(CliError::Invalid(anyhow!(
            "task {:?} attempt {} reported {status:?}, not Completed: there is nothing to review",
            task.id,
            attempt.n,
            status = report.status
        ))),
        None => Err(CliError::Invalid(anyhow!(
            "task {:?} attempt {} has not reported: run `shprd agent report` first",
            task.id,
            attempt.n
        ))),
    }
}

/// The attempt of a passed task that a review may look at again, or the refusal.
///
/// A passed task has a verdict on the commit its review saw; when its branch has
/// moved since, that verdict no longer covers the head, so the same attempt is
/// reviewed again at the current head. It needs the completed report a review
/// reads.
fn passed_attempt<'a>(env: &ReviewEnv<'_>, task: &'a Task) -> Result<&'a Attempt, CliError> {
    let attempt = task
        .attempts
        .last()
        .ok_or_else(|| CliError::Invalid(anyhow!("task {:?} has no attempt to review", task.id)))?;
    if !matches!(
        attempt.report.as_ref(),
        Some(report) if report.status == ReportStatus::Completed
    ) {
        return Err(CliError::Invalid(anyhow!(
            "task {:?} attempt {} has no completed report: there is nothing to review again",
            task.id,
            attempt.n
        )));
    }
    // A verdict that covers the branch's current head is final: a second review
    // of the same commit would only spend a round. The head that cannot be read
    // goes on to the review, whose diff reads it again and fails loudly.
    let head = shprd_git::land::task_tip(
        &env.spawn.ctx.root,
        Path::new(&attempt.worktree),
        &attempt.branch,
    )
    .ok();
    if let (Some(head), Some(reviewed)) = (head, shprd_core::rules::reviewed_head(task))
        && shprd_core::tick::same_commit(reviewed, &head)
    {
        return Err(CliError::Invalid(anyhow!(
            "task {:?} attempt {} already has a review verdict for the branch's current head: \
             there is nothing to review again until the branch moves",
            task.id,
            attempt.n
        )));
    }
    Ok(attempt)
}

/// The attempt a review may restart, or the refusal saying why not.
///
/// A restart is for a review that exists and is not decided: the attempt needs
/// a recorded request and no verdict, because once the review gate has passed or
/// failed, the review is over and the way forward is the next attempt, not a
/// second reviewer on this one.
fn restartable_attempt(task: &Task) -> Result<&Attempt, CliError> {
    // The request and the verdict are read before the status, because a verdict
    // is what moved the task to Passed or Failed: the caller needs to hear that
    // the review is decided, not that the task is no longer Reported.
    let attempt = task
        .attempts
        .last()
        .ok_or_else(|| CliError::Invalid(anyhow!("task {:?} has no attempt to review", task.id)))?;
    if attempt.reviews.is_empty() {
        return Err(CliError::Invalid(anyhow!(
            "task {:?} attempt {} has no review to restart: run `shprd agent review --task {}` first",
            task.id,
            attempt.n,
            task.id
        )));
    }
    if let Some(gate) = attempt
        .gates
        .iter()
        .rev()
        .find(|gate| gate.gate == REVIEW_GATE)
    {
        let decided = if gate.passed { "passed" } else { "failed" };
        return Err(CliError::Invalid(anyhow!(
            "task {:?} attempt {} already has a review verdict that {decided}: there is nothing to \
             restart, so start the next attempt instead",
            task.id,
            attempt.n
        )));
    }
    reviewed_attempt(task)
}

/// Refuses a review while one is already out for the same attempt.
///
/// A task is still `Reported` between its request and the verdict, so a second
/// plain review would look legal. It is not: the first reviewer is still
/// running, and recording a second request would overwrite the only record of
/// its tab. The way forward is `--again`, which closes that reviewer and starts
/// a fresh one.
fn refuse_pending_review(task: &Task, attempt: &Attempt) -> Result<(), CliError> {
    if attempt.reviews.is_empty() {
        return Ok(());
    }
    Err(CliError::Invalid(anyhow!(
        "task {:?} attempt {} already has a review requested and no verdict yet: pass --again to \
         replace it, or wait for the reviewer to write its findings",
        task.id,
        attempt.n
    )))
}

/// Refuses a restart the findings file says is a mistake.
///
/// The watchdog reads the reviewer's `findings.json` once it settles, so a
/// restart that deletes the file destroys finished work when the reviewer was
/// only just ahead of the watch. Two states are therefore refused, and both
/// leave the packet exactly as it was:
///
/// - findings that parse: the review is decided, and the next tick records the
///   verdict, so there is nothing to restart;
/// - a file younger than the watchdog's settle window: the reviewer may still
///   be writing, so what is on disk is not yet the review's last word.
///
/// A settled file that does not parse is the one case a restart may clear: the
/// watchdog escalates an invalid packet instead of deciding from it, so the
/// review genuinely has to be started over.
fn check_restartable_findings(
    reviews: &Path,
    run: &str,
    task: &str,
    attempt: u32,
) -> Result<(), CliError> {
    let path = findings_path(reviews, run, task, attempt);
    if !path.exists() {
        return Ok(());
    }
    if crate::cmd::verdict::read_findings(&path).is_ok() {
        return Err(CliError::Invalid(anyhow!(
            "the reviewer already wrote its findings: the watchdog will record the verdict"
        )));
    }
    if crate::cmd::watch::settled_mtime(&path).is_none() {
        return Err(CliError::Invalid(anyhow!(
            "the reviewer is still writing its findings; try again shortly"
        )));
    }
    Ok(())
}

/// Removes the findings file a previous reviewer may have left behind.
///
/// A reviewer writes `findings.json` when it is done, and the watchdog acts on
/// that file. A restart must not let a half-written file from the review it
/// replaces be read as the new review's verdict, so the packet is cleared of it
/// before the fresh reviewer starts. No file is the normal case, not a failure;
/// a file worth keeping never reaches here, because
/// [`check_restartable_findings`] refuses the restart first.
fn clear_findings(reviews: &Path, run: &str, task: &str, attempt: u32) -> Result<(), CliError> {
    let path = findings_path(reviews, run, task, attempt);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(CliError::other(
            anyhow!(err).context(format!("removing {}", path.display())),
        )),
    }
}

/// The role id a review resolves its reviewer from.
pub const REVIEWER_ROLE: &str = "reviewer";

/// The reviewer the settings name: the resolved `roles.reviewer` row.
///
/// It is plain data so the pick and the argv can be tested without a settings
/// file, and every field keeps the layer that supplied it: a value the old
/// `config.toml` still sets reads as [`Source::Legacy`], not as the person's own
/// settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewerRole {
    /// The program, in the words of the settings role.
    pub agent: Option<Sourced<String>>,
    /// The model, in the program's own words.
    pub model: Option<Sourced<String>>,
    /// The effort level, in the program's own words.
    pub effort: Option<Sourced<String>>,
    /// The access mode, one of the program's `[permissions]` ids.
    pub perm: Option<Sourced<String>>,
    /// Whether the role only reads, as the settings resolve it.
    pub readonly: bool,
    /// Whether the role may review: its kind is `reviewer`, or it only reads.
    pub may_review: bool,
    /// True when the person turned `review.cross_vendor` off: a reviewer of the
    /// author's own vendor, or of an unknown one, is then no reason to refuse or
    /// to label the review degraded. False (the default) holds the rule.
    pub same_vendor_ok: bool,
    /// The reviewer lines after the first, in order: the next one is used when
    /// the one before is not installed here or cannot review this change (it
    /// shares the author's vendor).
    pub fallbacks: Vec<WorkerLine>,
    /// The programs the run knows are out of quota or rate-limited right now:
    /// a review skips them for the next line instead of starting there.
    pub dry: Vec<DryProgram>,
    /// The list entries (`program` or `program/model`) whose run on this
    /// attempt already failed or hit a limit: a review skips each for the next
    /// entry, even when another entry names the same program.
    pub failed: Vec<FailedEntry>,
    /// True when `perm` came from a program line's own mode rather than the
    /// role's: a line's read-only mode cannot write the packet's `findings.json`,
    /// so a review never runs under it (see [`choose_main_reviewer`]).
    pub line_perm: bool,
}

/// What a [`DryProgram`] records for a program whose review failed to run on
/// this attempt (it is skipped for the failover, never remembered as spent).
const FAILED_REASON: &str = "failed to review";

/// A reviewer list entry whose run on one attempt failed or hit a limit.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FailedEntry {
    /// The entry: `program`, or `program/model`.
    pub key: String,
    /// The plain words for why, as the card says them.
    pub sentence: String,
}

/// What one attempt's reviews remember of the list entries they ran on, kept
/// beside the packet: the entry running now, and the ones that failed.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Entries {
    /// The entry the latest review started on.
    #[serde(default)]
    current: Option<String>,
    /// The entries a failover has moved off, in order.
    #[serde(default)]
    failed: Vec<FailedEntry>,
}

/// Where `task`'s attempt keeps its [`Entries`].
fn entries_path(reviews: &Path, run: &str, task: &str, attempt: u32) -> PathBuf {
    let packet = packet_dir(reviews, run, task, attempt);
    let name = packet
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    packet.with_file_name(format!("{name}.entries.json"))
}

fn read_entries(path: &Path) -> Entries {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_entries(path: &Path, entries: &Entries) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string(entries) {
        let _ = std::fs::write(path, text);
    }
}

/// The `program` or `program/model` key a chosen reviewer is listed by.
fn entry_key(agent: &str, model: Option<&str>) -> String {
    match model {
        Some(model) => format!("{agent}/{model}"),
        None => agent.to_owned(),
    }
}

/// A program the run recorded as out of quota, until a time or until someone
/// re-admits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DryProgram {
    /// The program's harness id.
    pub agent: String,
    /// Why, as the `Dry` event recorded it: `out of quota` or `rate-limited`,
    /// then the CLI's own phrase.
    pub reason: String,
    /// When it is expected back, ms since the epoch, when the CLI said.
    pub until_ms: Option<u64>,
}

impl DryProgram {
    /// The plain words for this program's state: `codex is out of quota until
    /// Dec 18`.
    pub fn sentence(&self) -> String {
        if self.reason == FAILED_REASON {
            return format!("{} could not finish the review", self.agent);
        }
        let state = if self.reason.starts_with("rate-limited") {
            "rate-limited"
        } else {
            "out of quota"
        };
        match self.until_ms.and_then(shprd_agents::exhausted::day_of) {
            Some(day) => format!("{} is {state} until {day}", self.agent),
            None => format!("{} is {state}", self.agent),
        }
    }
}

impl ReviewerRole {
    /// The role as one settings resolution answers it.
    ///
    /// The reviewer lines are the settings' own list, in its order: the role's
    /// `agent` first when it names one, else the first of `agents`. A role that
    /// lists its programs under `agents` alone is reviewed by the first of them,
    /// never by a program the old `config.toml` named.
    pub fn resolved(role: &ResolvedRole) -> Self {
        let lines = role.model_lines();
        let own_first = role
            .agent
            .as_ref()
            .is_some_and(|agent| lines.first().is_some_and(|line| line.agent == agent.value));
        let mut this = Self {
            agent: role.agent.clone(),
            model: role.model.clone(),
            effort: role.effort.clone(),
            perm: role.perm.clone(),
            readonly: role.readonly.value,
            may_review: role.may_review(),
            same_vendor_ok: false,
            fallbacks: lines.iter().skip(1).cloned().collect(),
            dry: Vec::new(),
            failed: Vec::new(),
            line_perm: false,
        };
        if !own_first && let Some(first) = lines.first() {
            let from = |value: &Option<String>| {
                value
                    .clone()
                    .map(|value| Sourced::new(value, role.agents.source))
            };
            this.agent = Some(Sourced::new(first.agent.clone(), role.agents.source));
            this.model = from(&first.model);
            this.effort = from(&first.effort);
            // The line's own access mode, else the role's.
            if first.perm.is_some() {
                this.perm = from(&first.perm);
                this.line_perm = true;
            }
        }
        this
    }

    /// A reviewer written the pre-M9 way, `program/model`, as the legacy layer
    /// names it.
    ///
    /// The model keeps every `/` after the program's, because a multi-model CLI
    /// names its provider there (`pi/deepseek/deepseek-v4.1-flash`).
    pub fn written(written: &str, effort: Option<&str>) -> Self {
        let trimmed = written.trim();
        let (agent, model) = match trimmed.split_once('/') {
            Some((program, model)) if !model.trim().is_empty() => {
                (program.trim(), Some(model.trim()))
            }
            _ => (trimmed, None),
        };
        let text = |value: &str| Sourced::new(value.to_owned(), Source::Legacy);
        Self {
            agent: Some(text(agent)).filter(|agent| !agent.value.is_empty()),
            model: model.map(text),
            effort: effort
                .map(str::trim)
                .filter(|effort| !effort.is_empty())
                .map(text),
            perm: None,
            // The legacy key named a reviewer, so the role reviews: the
            // built-in reviewer is a `reviewer` that only reads.
            readonly: true,
            may_review: true,
            same_vendor_ok: false,
            fallbacks: Vec::new(),
            dry: Vec::new(),
            failed: Vec::new(),
            line_perm: false,
        }
    }

    /// The recorded dry state of `agent`, when it is dry.
    fn dry_entry(&self, agent: &str) -> Option<&DryProgram> {
        self.dry.iter().find(|dry| dry.agent == agent)
    }

    /// Why the list entry `key` already failed on this attempt, when it did.
    fn failed_entry(&self, key: &str) -> Option<String> {
        self.failed
            .iter()
            .find(|failed| failed.key == key)
            .map(|failed| failed.sentence.clone())
    }

    /// The program, when the role names one.
    pub fn agent(&self) -> Option<&str> {
        self.agent
            .as_ref()
            .map(|agent| agent.value.trim())
            .filter(|agent| !agent.is_empty())
    }

    /// The model, when the role names one.
    pub fn model(&self) -> Option<&str> {
        self.model
            .as_ref()
            .map(|model| model.value.trim())
            .filter(|model| !model.is_empty())
    }

    /// The effort, when the role names one.
    pub fn effort(&self) -> Option<&str> {
        self.effort
            .as_ref()
            .map(|effort| effort.value.trim())
            .filter(|effort| !effort.is_empty())
    }

    /// The access mode, when the role names one.
    pub fn perm(&self) -> Option<&str> {
        self.perm
            .as_ref()
            .map(|perm| perm.value.trim())
            .filter(|perm| !perm.is_empty())
    }

    /// The program and model as the old one-word agent string would write them.
    fn written_agent(&self) -> Option<String> {
        let agent = self.agent()?;
        Some(match self.model() {
            Some(model) => format!("{agent}/{model}"),
            None => agent.to_owned(),
        })
    }
}

/// The agent a review runs on, with everything needed to start it.
#[derive(Debug, Clone)]
pub struct Reviewer {
    /// The program name, which is the harness spec id.
    pub agent: String,
    /// The model to select, when the configured string carried one.
    pub model: Option<String>,
    /// The effort level, when the role names one.
    pub effort: Option<String>,
    /// The access mode the role names, when the program offers it.
    pub perm: Option<String>,
    /// The harness spec the program runs from: how to start it, and how a
    /// reviewer is confined.
    pub spec: HarnessSpec,
    /// The prompts the CLI waits on a human to answer before it reads anything.
    pub blocking_prompts: Vec<BlockingPrompt>,
    /// The lines the program's TUI prints once it can take its turn.
    pub ready_lines: Vec<String>,
    /// Whether the host can be expected to report this program's status.
    pub own_status: bool,
    /// Whether this review is cross-vendor or degraded.
    pub degraded: bool,
    /// A one-line note to show the human when a flag had no effect.
    pub note: Option<String>,
    /// The plain sentence for the task's card when this reviewer is not the
    /// first choice because the first is out of quota.
    pub card_note: Option<String>,
}

impl Reviewer {
    /// The readiness this reviewer's program has, as the delivery needs it.
    fn readiness(&self) -> deliver::Readiness<'_> {
        deliver::Readiness {
            lines: &self.ready_lines,
            prompts: &self.blocking_prompts,
            own_status: self.own_status,
        }
    }
}

/// Picks the reviewer for one attempt.
///
/// The rule is the one AGENTS.md states: a change is reviewed by an agent from a
/// different vendor than the one that wrote it, and a review that cannot meet
/// that rule is labelled rather than pretended. The vendor compared here is the
/// vendor of the *model* each side runs, never the program name: a `pi` worker
/// on DeepSeek reviewed by a `pi` reviewer on Claude is cross-vendor, and a `pi`
/// worker on Claude reviewed by Claude Code is not. An agent whose family cannot
/// be proven, such as one running a router, is never assumed independent.
///
/// The reviewer is the `roles.reviewer` row the settings resolve, so the program,
/// model, effort, access mode and the read-only rule all come from one place;
/// the pre-M9 `[roster] reviewer` reaches the same answer through the settings'
/// legacy layer. The cross-vendor check is made against this resolved reviewer,
/// never against a separate config value.
pub fn choose_reviewer(
    role: &ReviewerRole,
    author: &str,
    author_model: Option<&str>,
    programs: &[Program],
    degraded: bool,
) -> Result<Reviewer, CliError> {
    // A program the run knows is out of quota is not tried: the next line is.
    let main_dry: Option<String> = role.agent().and_then(|agent| {
        role.dry_entry(agent)
            .map(DryProgram::sentence)
            .or_else(|| role.failed_entry(&entry_key(agent, role.model())))
    });
    let main = match &main_dry {
        Some(sentence) => Err(CliError::Invalid(anyhow!(sentence.clone()))),
        None => choose_main_reviewer(role, author, author_model, programs, degraded),
    };
    if role.fallbacks.is_empty() && main_dry.is_none() {
        return main;
    }
    // The main reviewer stands when it can start here: the next lines are for a
    // program that is not installed, one that is out of quota, or one that
    // cannot review this change.
    let why = match &main {
        Ok(chosen) if installed(programs, &chosen.agent) => return main,
        Ok(chosen) => format!("`{}` is not installed here", chosen.agent),
        Err(error) => error.to_string(),
    };
    let mut spent: Vec<String> = main_dry.iter().cloned().collect();
    for line in &role.fallbacks {
        if let Some(dry) = role.dry_entry(&line.agent) {
            spent.push(dry.sentence());
            continue;
        }
        if let Some(sentence) = role.failed_entry(&line.agent_ref()) {
            spent.push(sentence);
            continue;
        }
        let fallback = line.agent_ref();
        let mut next = ReviewerRole::written(&fallback, line.effort.as_deref().or(role.effort()));
        next.perm = line
            .perm
            .as_deref()
            .map(|perm| Sourced::new(perm.to_owned(), Source::You));
        next.line_perm = next.perm.is_some();
        next.readonly = role.readonly;
        next.may_review = role.may_review;
        next.same_vendor_ok = role.same_vendor_ok;
        if let Ok(mut chosen) =
            choose_main_reviewer(&next, author, author_model, programs, degraded)
            && installed(programs, &chosen.agent)
        {
            chosen.note = Some(format!(
                "note: the fallback reviewer `{fallback}` reviews, because {why}"
            ));
            // A fallback always says why: the main reviewer's own trouble, then
            // any line that was out of quota on the way.
            let mut reasons = spent.clone();
            if main_dry.is_none() {
                reasons.insert(0, why.clone());
            }
            chosen.card_note = Some(format!(
                "{}; {} reviews instead",
                reasons.join("; "),
                reviewer_label(&chosen.agent, chosen.model.as_deref())
            ));
            return Ok(chosen);
        }
    }
    if !spent.is_empty() {
        // Every program that could review is out of quota: the one plain
        // sentence the person's card is made of.
        return Err(CliError::Invalid(anyhow!(
            "{NO_REVIEWER_LEFT}: {}",
            spent.join("; ")
        )));
    }
    // No line can do better: the main reviewer's own answer stands.
    main
}

pub use shprd_core::review::NO_REVIEWER_LEFT;

/// A reviewer as a person reads it: the model's family word, then the program,
/// `GLM (pi)`; the bare program when no model is named.
pub fn reviewer_label(agent: &str, model: Option<&str>) -> String {
    let family = model
        .and_then(|model| model.rsplit('/').next())
        .map(|name| {
            name.chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect::<String>()
        })
        .filter(|word| !word.is_empty());
    match family {
        Some(word) if word.len() <= 4 => format!("{} ({agent})", word.to_ascii_uppercase()),
        Some(word) => {
            let mut chars = word.chars();
            let head = chars.next().map(|c| c.to_ascii_uppercase());
            let rest: String = chars.collect();
            format!("{}{rest} ({agent})", head.unwrap_or_default())
        }
        None => agent.to_owned(),
    }
}

/// Whether the program is installed on this machine.
fn installed(programs: &[Program], id: &str) -> bool {
    programs
        .iter()
        .any(|program| program.spec.id == id && program.installed)
}

/// Picks the one reviewer a [`ReviewerRole`] names, with no fallback.
fn choose_main_reviewer(
    role: &ReviewerRole,
    author: &str,
    author_model: Option<&str>,
    programs: &[Program],
    degraded: bool,
) -> Result<Reviewer, CliError> {
    let raw = role.written_agent().ok_or_else(|| {
        CliError::Invalid(anyhow!(
            "no reviewer is configured: set one with `shprd settings set roles.reviewer.agent \
             <program>` and `roles.reviewer.model <model>`, or the old way with `shprd set \
             reviewer <program>/<model>`"
        ))
    })?;
    if !role.may_review {
        return Err(CliError::Invalid(anyhow!(
            "the role `reviewer` may not review: only a role of kind `reviewer`, or one marked \
             readonly, may review; set `roles.reviewer.kind = \"reviewer\"` or \
             `roles.reviewer.readonly = true`"
        )));
    }
    let specs: Vec<HarnessSpec> = spawn::spec_table(programs);
    let parsed = AgentRef::parse(&raw, &specs).map_err(|err| {
        CliError::Invalid(anyhow!(err).context(format!(
            "the configured reviewer `{raw}` is not a usable agent"
        )))
    })?;
    let program = programs
        .iter()
        .find(|program| program.spec.id == parsed.program)
        .ok_or_else(|| {
            CliError::Invalid(anyhow!(
                "no harness spec for the reviewer {:?} in the data directory",
                parsed.program
            ))
        })?;
    let families = families_table();
    let author_vendor = author_vendor(&specs, author, author_model, &families);
    let reviewer_vendor = agent_vendor(&parsed, &specs, &families);
    // A read-only mode of a program whose session record cannot be read cannot
    // hand in a verdict: the mode is passed over and the card says so.
    let blind_readonly = role.perm().filter(|perm| {
        program.spec.permissions.readonly.as_deref() == Some(*perm)
            && program.spec.transcript.format.is_none()
    });
    let skipped_note = blind_readonly.map(|perm| {
        format!(
            "the access mode `{perm}` of `{raw}` was passed over: it has no tool that writes \
             findings and shprd cannot read its session record, so it could never hand in a \
             verdict; it reviews in its own default mode"
        )
    });
    let mut reviewer = Reviewer {
        agent: parsed.program,
        model: parsed.model,
        // The role's effort is applied where the CLI takes one; a program with
        // no effort flag runs at its own default.
        effort: role.effort().map(str::to_owned),
        // The mode is kept only when the program offers it, and never when it is
        // the program's full-access one: a reviewer may not act unprompted.
        perm: role
            .perm()
            .filter(|id| program.spec.permissions.mode(id).is_some())
            .filter(|id| program.spec.permissions.full.as_deref() != Some(*id))
            // A program line's read-only mode (pi's `--tools read,grep,find,ls`)
            // has no tool that writes `findings.json`: the reviewer would read
            // the diff, say its findings on the screen and never land a verdict.
            // The role's own explicit mode is still honoured.
            .filter(|id| {
                !(role.line_perm && program.spec.permissions.readonly.as_deref() == Some(*id))
            })
            .filter(|id| blind_readonly != Some(*id))
            .map(str::to_owned),
        spec: program.spec.clone(),
        blocking_prompts: program.spec.blocking_prompts.clone(),
        // The brief is already in the reviewer's context, so a footer that
        // shows a fresh session shows a share above zero.
        ready_lines: deliver::lines_with_brief_in_context(&program.spec.ready.screen),
        own_status: !program.spec.status.needs_the_host(),
        // `--degraded` is only recorded where the review needs the label: the
        // branches below set it, and it stays false for an independent review.
        degraded: false,
        note: None,
        card_note: skipped_note,
    };
    // `review.cross_vendor = false` is the person's own answer: any reviewer will
    // do, and nothing about this review is labelled degraded.
    if role.same_vendor_ok {
        return Ok(reviewer);
    }
    // The run log keeps the author's program and model apart; both name the
    // agent in a message.
    let author_label = match author_model {
        Some(model) => format!("{author}/{model}"),
        None => author.to_owned(),
    };
    // An agent whose family nothing proves is never independent: assuming
    // otherwise would pass a review that may share the author's vendor.
    let unknown = match (&author_vendor, &reviewer_vendor) {
        (Some(_), Some(_)) => None,
        (None, _) => Some(author_label.as_str()),
        (_, None) => Some(raw.as_str()),
    };
    if let Some(agent) = unknown {
        if !degraded {
            return Err(CliError::Invalid(anyhow!(
                "cannot prove the reviewer is a different vendor: {agent} has no known model \
                 family: set a reviewer with a known family in `roles.reviewer`, or pass \
                 --degraded to review anyway"
            )));
        }
        eprintln!(
            "warning: cannot prove the reviewer is a different vendor: {agent} has no known \
             model family: this review is {DEGRADED_LABEL}"
        );
        reviewer.degraded = true;
    } else if author_vendor == reviewer_vendor {
        let vendor = reviewer_vendor.as_deref().unwrap_or_default().to_owned();
        if !degraded {
            return Err(CliError::Invalid(anyhow!(
                "the reviewer `{raw}` and `{author_label}`, which wrote this change, both run \
                 models from the {vendor} family: set a reviewer from another vendor in \
                 `roles.reviewer`, or pass --degraded to review anyway"
            )));
        }
        eprintln!(
            "warning: the reviewer `{raw}` and `{author_label}` both run models from the \
             {vendor} family: this review is {DEGRADED_LABEL}"
        );
        reviewer.degraded = true;
    } else if degraded {
        // The reviewer is provably from another family, so the flag was not
        // needed: say so once rather than labelling a sound review.
        reviewer.note = Some(format!(
            "note: --degraded was ignored: the reviewer `{raw}` uses the {} family, which differs \
             from the author's",
            reviewer_vendor.as_deref().unwrap_or_default()
        ));
    }
    Ok(reviewer)
}

/// The model family table the data directory ships, or an empty one.
///
/// An empty table knows no family, so every vendor is unknown and every review
/// must say so: a table that cannot be read may never make a reviewer look
/// independent.
fn families_table() -> Families {
    crate::cmd::roster::resolve_data_dir()
        .families()
        .unwrap_or_default()
}

/// The family of the model the author wrote the change with.
///
/// The run log records the author's program and its model separately, and both
/// are needed: `pi` on DeepSeek and `pi` on Claude are different families.
/// [`None`] when the program names no harness, no model was recorded, or the
/// model is one no family claims.
fn author_vendor(
    specs: &[HarnessSpec],
    agent: &str,
    model: Option<&str>,
    families: &Families,
) -> Option<String> {
    let parsed = AgentRef {
        program: agent.to_owned(),
        model: model.map(str::to_owned),
    };
    agent_vendor(&parsed, specs, families)
}

/// What a reviewer's brief says, as data, so its rendering is testable alone.
pub struct ReviewBrief<'a> {
    /// The task being reviewed.
    pub task: &'a Task,
    /// The run id.
    pub run: &'a str,
    /// The attempt number.
    pub attempt: u32,
    /// The program the reviewer runs.
    pub agent: &'a str,
    /// The model it runs, when one was chosen.
    pub model: Option<&'a str>,
    /// The folder the reviewer reads and writes in.
    pub dir: &'a str,
    /// Whether the review is degraded, and so must say so.
    pub degraded: bool,
    /// Whether image proof was left out because the reviewer's model cannot
    /// read images.
    pub images_withheld: bool,
    /// The reviewer role's standing words, when its prompt can be read.
    pub prompt: Option<&'a str>,
    /// Whether the packet holds a disposable copy of the code ([`COPY_DIR`]).
    pub copy: bool,
}

/// Renders the brief a reviewer reads before its first turn.
///
/// It names the three files the reviewer may read, says plainly that the
/// repository is off limits, and ends by telling the reviewer to write its
/// findings and stop: the reviewer runs no `shprd` command, because its folder
/// is outside the repository and the engine records the verdict instead.
pub fn render_review_brief(input: &ReviewBrief<'_>) -> String {
    let mut out = String::new();
    if let Some(prompt) = input.prompt {
        out.push_str(prompt.trim_end());
        out.push_str("\n\n");
    }
    out.push_str(&format!(
        "# REVIEW {} {}\n\n",
        input.task.id, input.task.title
    ));
    out.push_str(&format!(
        "run `{}`, attempt {}, reviewer `{}`{}\nyour folder: `{}`\n\n",
        input.run,
        input.attempt,
        input.agent,
        match input.model {
            Some(model) => format!(" ({model})"),
            None => String::new(),
        },
        input.dir
    ));
    if input.degraded {
        out.push_str(&format!(
            "this review is labelled **{DEGRADED_LABEL}**: the reviewer shares a vendor with \
             the agent that wrote the change, so it is not an independent review. Say so in \
             your findings.\n\n"
        ));
    }
    out.push_str("## Files\n\n");
    out.push_str("Read these, in this folder, in this order:\n\n");
    out.push_str("1. `contract.md` — the task, what \"done\" meant, what the agent reported, and the asks it raised with the person's answers\n");
    out.push_str(
        "2. `diff.patch` — the whole change, against its merge base with the branch the task lands into (`contract.md` names it)\n",
    );
    out.push_str("3. `proof/` — copies of the proof files the worker named, when it named any; `contract.md` says where each one is\n");
    out.push_str("4. `findings.schema.json` — the shape of what you write\n");
    if !input.copy {
        out.push('\n');
    }
    if input.copy {
        out.push_str(&format!(
            "5. `{COPY_DIR}/` — a disposable copy of the task's code at the head under review. You may read it, build it, run its tests and run the app there; whatever you change in it is thrown away and never reaches the task's branch.\n\n"
        ));
    }
    let earlier = earlier_findings_list(input.task);
    if !earlier.is_empty() {
        out.push_str(&format!(
            "## Later round: check only these\n\nAn earlier review failed. Check that each finding below is fixed and report the ones that are not. Report a new finding only when it is `critical` and carries proof; raise nothing else.\n\n{earlier}\n"
        ));
    }
    out.push_str("Mark a fault that was already there before this task with `\"pre_existing\": true`: it is a note and never sends the work back. A `critical` finding needs a `proof` (a reproduction or test output) or it counts as major.\n");
    out.push_str("Write `findings.json` in this folder once: a JSON array of `{severity, title, location, detail, pre_existing, proof}` (the last two optional), where severity is one of `critical`, `major`, `minor` or `trivial`. Write nothing else, and nothing outside this folder.\n");
    out.push_str("If you have no tool that writes a file, end your last message with that same JSON array in one fenced `json` block and nothing after it: the engine reads it from there and writes `findings.json` itself.\n");
    if input.images_withheld {
        out.push_str("\nYour model cannot read images, so the screenshots the worker named are not in this folder: you cannot see them. `contract.md` lists them. Their being present is enough: raise no finding for screenshots you could not open, the person can open them on the board. A proof that is missing altogether is still a finding.\n");
    }
    out
}

/// Waits between tries when the host does not answer a reviewer launch.
const LAUNCH_BACKOFF_MS: [u64; 2] = [500, 2000];

/// Opens the reviewer's tab in `dir` and starts its CLI there.
///
/// The tab's cwd is the packet folder, never the worktree: where a reviewer's
/// shell starts is the difference between reading a diff and editing the code.
/// Returns the tab's id and title.
fn open_reviewer(
    mux: &dyn Host,
    env: &ReviewEnv<'_>,
    task: &str,
    reviewer: &Reviewer,
    dir: &Path,
    brief: &ReviewBrief<'_>,
    brief_path: &Path,
) -> Result<(shprd_mux::TabId, String), CliError> {
    // The reviewer is a second agent of the task and starts the way the worker
    // did: headless where the host can be, a tab of the repository's one space
    // where it cannot. It is the coordinator's child, like the worker.
    let space = spawn::agent_space(mux, &env.spawn)?;
    let title = reviewer_title(&reviewer.agent, task);
    let text = render_review_brief(brief);
    let (mut argv, brief_in_args) = reviewer_argv(
        &reviewer.spec,
        reviewer.model.as_deref(),
        reviewer.effort.as_deref(),
        reviewer.perm.as_deref(),
        &text,
        brief_path,
    )?;
    deliver::check_brief_file(
        reviewer.spec.launch.system_prompt_args.as_deref(),
        brief_path,
    )
    .map_err(|why| CliError::other(anyhow!("cannot start the reviewer: {why}")))?;
    let pairs = env_pairs(launch_env(
        &env.spawn.base_env,
        EnvRole::Reviewer,
        &EnvContext {
            actor: format!("agent:{}", reviewer.agent),
            task: Some(task.to_string()),
            run: Some(env.spawn.run.clone()),
            repo: real_dir(dir),
            home: Some(env.spawn.home.clone()),
            bin: shprd_agents::env::service_bin(),
            data: env.spawn.data_dir.env_value().map(Path::to_path_buf),
        },
    ));
    let parent = spawn::coordinator_pane_of(&env.spawn.home, &env.spawn.ctx.root, mux, &space);
    // Codex refuses to start a shell when a writable root goes through a
    // symlink, and the reviewer's cwd is its writable root: always hand it the
    // folder's real path, whatever spelling the packet was reached by.
    let real_cwd = real_dir(dir);
    // The packet folder is one shprd made, so no first-run dialog may ask about
    // it: a Claude reviewer sat on its folder-trust question and never got its
    // kickoff.
    spawn::trust_launch_folder(&reviewer.agent, &real_cwd, &env.spawn.base_env, &mut argv);
    // A host that does not answer once may answer a moment later: the request
    // is already in the log, and a failed start would otherwise wait for a
    // person to run `review --again`.
    let launch = shprd_mux::AgentLaunch {
        space: &space.id,
        title: &title,
        argv: &argv,
        env: &pairs,
        cwd: &real_cwd,
        role: shprd_mux::AgentRole::Reviewer,
        task: Some(task),
        program: &reviewer.agent,
        parent: parent.as_ref(),
    };
    let tab = launch_reviewer(mux, &env.spawn, &launch, &LAUNCH_BACKOFF_MS)
        .map_err(|err| CliError::other(anyhow!(err).context("starting the reviewer")))?;
    // The tab is recorded right after the launch, before the brief goes in, so
    // a crash from here on leaves a tab the watchdog can find, not a reviewer
    // nobody tracks.
    let record = tab_record_path(&env.spawn.briefs_dir, &env.spawn.run, task, brief.attempt);
    spawn::write_tab(&record, &tab.id);
    // The tab exists from here on, so every failure closes it again.
    let started = deliver_review_turn(mux, env, reviewer, task, &text, &tab, brief_in_args);
    match started {
        Ok(()) => Ok((tab.id, title)),
        Err(err) => {
            spawn::close_tab(mux, &tab.id);
            let _ = std::fs::remove_file(&record);
            Err(err)
        }
    }
}

/// Starts the reviewer, trying again after each pause in `backoff` when the host
/// failed the launch.
///
/// A launch the host answered too late can have started the reviewer all the
/// same: retrying blind would put a second one on the same findings file
/// (NS18). After a timeout the host is looked at for several seconds (as for a
/// worker, S12); the reviewer that is up is adopted, any more are closed, and
/// only when none shows up is the launch tried again.
pub(crate) fn launch_reviewer(
    mux: &dyn Host,
    env: &spawn::SpawnEnv<'_>,
    launch: &shprd_mux::AgentLaunch<'_>,
    backoff: &[u64],
) -> Result<shprd_mux::Tab, shprd_mux::MuxError> {
    let task = launch.task.unwrap_or_default();
    let mut tries = 0_usize;
    loop {
        match mux.spawn_agent(launch) {
            Ok(tab) => return Ok(tab),
            Err(err) if tries < backoff.len() => {
                if err.may_have_taken_effect() {
                    let mut up = spawn::late_agents(mux, env, task, shprd_mux::AgentRole::Reviewer);
                    if !up.is_empty() {
                        let adopted = up.remove(0);
                        for extra in up {
                            spawn::close_tab(mux, &extra.id);
                        }
                        return Ok(adopted);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(backoff[tries]));
                tries += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

/// The title of a reviewer's tab: `<agent>·<task>·review`.
///
/// The `review` suffix is what keeps a reviewer's tab from reading as the
/// worker's, now that the role glyphs are gone: the two sit in the same space,
/// one tab apart, so the titles are what tells them apart.
fn reviewer_title(agent: &str, task: &str) -> String {
    format!("{agent}·{task}·review")
}

/// Hands the reviewer's brief to the CLI that is already running in `tab`.
///
/// A brief that does not arrive is reported, never fatal: the CLI is running,
/// and the human can resend the brief into the tab. A lost first delivery is
/// retried once by [`deliver_review_brief`] before it is reported.
fn deliver_review_turn(
    mux: &dyn Host,
    env: &ReviewEnv<'_>,
    reviewer: &Reviewer,
    task: &str,
    rendered: &str,
    tab: &shprd_mux::Tab,
    brief_in_args: bool,
) -> Result<(), CliError> {
    // A brief that arrived as a system prompt leaves the CLI idle, waiting for a
    // first turn, so it gets the same one-line kickoff a worker gets; a reviewer
    // whose CLI has no system-prompt flag gets the whole brief typed in.
    let (text, what) = if brief_in_args {
        (deliver::KICKOFF, "review kickoff")
    } else {
        (rendered, "review brief")
    };
    let started = std::time::Instant::now();
    let delivery = deliver_review_brief(mux, env, reviewer, tab, text);
    let Some(reason) = delivery.reason() else {
        return Ok(());
    };
    let waited_ms = started.elapsed().as_millis();
    eprintln!("warning: {what} not delivered: {reason}; the brief is beside the review packet");
    let state = env.spawn.ctx.state().ok();
    let reviews = state
        .as_ref()
        .and_then(|state| state.tasks.get(task))
        .and_then(|entry| entry.latest_attempt())
        .map(|attempt| attempt.reviews.as_slice())
        .unwrap_or_default();
    let request_seq = reviews.last().map(|request| request.seq);
    // A reviewer that is already working, or whose review already has a result,
    // got its turn after all: the detection was late, not the delivery lost.
    let answered = state
        .as_ref()
        .and_then(|state| state.tasks.get(task))
        .and_then(|entry| entry.latest_attempt())
        .is_some_and(|attempt| {
            attempt.gates.iter().any(|gate| {
                gate.gate == shprd_core::gate::REVIEW_GATE
                    && request_seq.is_some_and(|seq| gate.seq > seq)
            })
        });
    let working = matches!(
        mux.agent_state(&tab.root_pane),
        Ok(shprd_mux::AgentState::Working)
    );
    if answered || working {
        eprintln!("note: the reviewer is already working, so no escalation is raised");
        return Ok(());
    }
    // With more than one review request on the attempt the card says which it is about.
    let which = match request_seq {
        Some(seq) if reviews.len() > 1 => format!(" (review request #{seq})"),
        _ => String::new(),
    };
    let escalation = EventKind::Escalated {
        task: Some(task.to_string()),
        // The ledger says which turn was lost, the way the warning does: a
        // kickoff that never arrived and a brief that never arrived are fixed
        // the same way but are different causes to read.
        body: match delivery.blocked_by(&reviewer.agent) {
            Some(cause) => format!("{what} not delivered: {cause}{which}"),
            None => format!("{what} not delivered{which}"),
        },
        default_action: format!(
            "press Retry review on the task in the Tasks pane, which closes the reviewer \
             tab and delivers the {what} again ({reason}; tried for {waited_ms} ms in all); \
             never type into the reviewer's tab"
        ),
    };
    if let Err(err) = env.spawn.ctx.commit(escalation) {
        eprintln!("warning: could not record the escalation: {err}");
    }
    Ok(())
}

/// Hands the reviewer its brief, giving a lost first delivery one more chance.
///
/// A freshly started CLI is not always ready for its first prompt: the host may
/// not have detected the agent yet, or the pane may still be settling. Neither
/// means the review is lost, so the brief is offered a second time after
/// [`ReviewEnv::brief_retry_wait`] before the human is told. One retry covers a
/// start-up race; a reviewer that is genuinely stuck still produces exactly one
/// warning and one escalation, and they carry the reason the last attempt gave.
fn deliver_review_brief(
    mux: &dyn Host,
    env: &ReviewEnv<'_>,
    reviewer: &Reviewer,
    tab: &shprd_mux::Tab,
    text: &str,
) -> deliver::Delivery {
    let wait = env.spawn.ready_wait;
    let readiness = reviewer.readiness();
    let first = deliver::deliver_brief(mux, &tab.root_pane, text, &readiness, wait);
    if first.ready().is_some() {
        return first;
    }
    // A prompt waiting on a human is not a start-up race: the second attempt
    // would type the brief over the question the person has to answer.
    if matches!(first, deliver::Delivery::Blocked { .. }) {
        return first;
    }
    std::thread::sleep(env.brief_retry_wait);
    deliver::deliver_brief(mux, &tab.root_pane, text, &readiness, wait)
}

/// The argv a reviewer's CLI starts with.
///
/// The order is the base command, the flags that confine a reviewer's tools
/// ([`review_confinement`]), the model, the effort, and finally the brief as the
/// system prompt. A reviewer never gets [`LaunchSpec::auto_approve`]: it runs
/// beside a human, so its tools must prompt rather than act unprompted, and a
/// reviewer that could silently write could read or change the worktree the
/// brief told it to leave alone. The second element says whether the brief went
/// in as an argument, which is also what says whether it has to be typed in
/// instead.
fn reviewer_argv(
    spec: &HarnessSpec,
    model: Option<&str>,
    effort: Option<&str>,
    perm: Option<&str>,
    brief: &str,
    brief_path: &Path,
) -> Result<(Vec<String>, bool), CliError> {
    let launch = &spec.launch;
    let mut argv = launch.interactive.clone();
    argv.extend(review_confinement(spec, perm));
    let values = Values {
        model: model.map(str::to_string),
        effort: effort.map(str::to_string),
        prompt: Some(brief.to_string()),
        prompt_file: Some(brief_path.display().to_string()),
        session: None,
    };
    argv.extend(render(spec, deliver::model_args(launch, model), &values)?);
    if let (Some(effort_args), Some(_)) = (&launch.effort_args, effort) {
        argv.extend(render(spec, effort_args, &values)?);
    }
    let mut brief_in_args = false;
    if let Some(system_prompt_args) = &launch.system_prompt_args {
        argv.extend(render(spec, system_prompt_args, &values)?);
        brief_in_args = true;
    }
    Ok((argv, brief_in_args))
}

/// The flags that confine a reviewer's tools, before the model.
///
/// A role that names an access mode the program offers gets exactly that mode,
/// unless it is the program's full-access one: a reviewer may not act
/// unprompted, so a full-access mode is refused here as the settings check
/// refuses it, and the program's own reviewer confinement applies instead.
/// A role that names no mode keeps [`LaunchSpec::reviewer_args`], which is the
/// program's own answer to "how does a reviewer stay out of the worktree and
/// still write its findings": codex's workspace-write sandbox is that answer.
///
/// A role marked read-only is not handed the program's read-only *tool set*
/// when it names no mode: for codex and pi those modes (`-s read-only`,
/// `--tools read,grep,find,ls`) cannot write the packet's `findings.json`, so
/// the review would never produce a verdict. The program's reviewer confinement
/// is what keeps such a reviewer out of the worktree instead. A role that names
/// a read-only mode explicitly still gets it, as does one that names any other
/// mode the program offers.
fn review_confinement(spec: &HarnessSpec, perm: Option<&str>) -> Vec<String> {
    if let Some(mode) = perm.and_then(|id| spec.permissions.mode(id))
        && spec.permissions.full.as_deref() != Some(mode.id.as_str())
    {
        return mode.args.clone();
    }
    spec.launch.reviewer_args.clone().unwrap_or_default()
}

/// Renders one argument template, naming the template when it cannot be filled.
fn render(
    spec: &HarnessSpec,
    template: &[String],
    values: &Values,
) -> Result<Vec<String>, CliError> {
    render_args(template, values).map_err(|err| {
        CliError::other(anyhow!(err).context(format!(
            "filling the launch arguments {template:?} of {:?}",
            spec.launch.interactive
        )))
    })
}

/// Flattens a launch environment into the pairs [`Host::spawn`] takes: set
/// entries
/// first, then the removals, both in name order.
fn env_pairs(diff: LaunchEnv) -> Vec<(String, Option<String>)> {
    let mut pairs: Vec<(String, Option<String>)> = diff
        .set
        .into_iter()
        .map(|(name, value)| (name, Some(value)))
        .collect();
    pairs.extend(diff.remove.into_iter().map(|name| (name, None)));
    pairs
}

/// Opens a cross-vendor reviewer on a task's latest completed attempt.
///
/// The order is the one [`spawn`] uses: every rule is checked and every decision
/// is made before the first side effect, so a refused review leaves nothing
/// behind. The effects then run in the order the packet needs: the files the
/// reviewer reads, the brief that points at them, and only then the tab.
pub fn review(
    mux: &dyn Host,
    env: &ReviewEnv<'_>,
    req: &ReviewRequest,
) -> Result<ReviewReport, CliError> {
    let state = env.spawn.ctx.state()?;
    let task = spawn::task_of(&state, &req.task)?;
    // A passed task whose branch moved after its review is reviewed again at its
    // current head: the same attempt, its old verdict replaced by the new one.
    let rereview = task.status == TaskStatus::Passed;
    let attempt = if rereview {
        passed_attempt(env, task)?
    } else if req.again {
        restartable_attempt(task)?
    } else {
        let attempt = reviewed_attempt(task)?;
        // One reviewer at a time on one attempt: a second plain review would
        // append a second request, overwrite the tab record and leave the first
        // reviewer running with nothing naming it. Only `--again` replaces a
        // review that is still out.
        refuse_pending_review(task, attempt)?;
        refuse_clashing_hand_in(env, &state, task, attempt)?;
        attempt
    };
    // A failover skips the list entries whose run already failed on this
    // attempt, so the next entry is tried even when it names the same program
    // with another model. A person's review starts the memory over.
    let mut role = env.reviewer.clone();
    let entries_file = entries_path(&env.reviews_dir, &env.spawn.run, &req.task, attempt.n);
    let mut entries = read_entries(&entries_file);
    match &req.recovery {
        None => entries.failed.clear(),
        Some((shprd_core::review::Recovery::Failover { tried }, why)) => {
            if let Some(current) = entries.current.clone()
                && !entries.failed.iter().any(|failed| failed.key == current)
            {
                let program = current.split('/').next().unwrap_or(&current);
                let sentence = if why.starts_with(program) {
                    why.replacen(program, &current, 1)
                } else {
                    format!("{current}: {why}")
                };
                entries.failed.push(FailedEntry {
                    key: current,
                    sentence,
                });
            }
            write_entries(&entries_file, &entries);
            if entries.failed.is_empty() {
                // No entry is remembered (an older run): skip by program.
                for agent in tried {
                    role.dry.push(DryProgram {
                        agent: agent.clone(),
                        reason: String::from(FAILED_REASON),
                        until_ms: None,
                    });
                }
            }
        }
        Some((shprd_core::review::Recovery::Retry, _)) => {}
    }
    role.failed = entries.failed.clone();
    let mut reviewer = choose_reviewer(
        &role,
        &attempt.agent,
        attempt.model.as_deref(),
        &env.spawn.programs,
        req.degraded,
    )?;
    if let Some((step, reason)) = &req.recovery {
        let label = reviewer_label(&reviewer.agent, reviewer.model.as_deref());
        let prefix = match step {
            shprd_core::review::Recovery::Retry => shprd_core::review::RETRY_NOTE,
            shprd_core::review::Recovery::Failover { .. } => shprd_core::review::FAILOVER_NOTE,
        };
        let line = format!("{prefix}{label} because {reason}");
        // The log keeps the reason; the card shows the short line.
        eprintln!("note: {}: {line}", req.task);
        reviewer.card_note = Some(line);
    }
    if let Some(note) = &reviewer.note {
        eprintln!("{note}");
    }
    // The reviewer's standing words are read before any effect: a prompt that
    // cannot be read must leave no packet, tab or event behind.
    let prompt = spawn::role_prompt(&env.spawn, "reviewer")?;
    // A restart replaces the review it restarts: the old reviewer's tab is
    // closed and any findings it half-wrote are removed before the packet is
    // rebuilt, so nothing reads a stale verdict as this review's.
    if req.again || rereview {
        // Refused before the first side effect, because a closed tab and a
        // removed file are not undone by an error on the next line.
        // A passed task's findings belong to the verdict it already has, for
        // the old head: they are not a review in flight, so they are replaced.
        if !rereview {
            check_restartable_findings(&env.reviews_dir, &env.spawn.run, &task.id, attempt.n)?;
        }
        close_reviewer(
            mux,
            &env.spawn.briefs_dir,
            &env.spawn.run,
            &task.id,
            attempt.n,
        )?;
    }
    // Whatever stands at the findings path before the request is not this
    // review's verdict (an earlier review left it, or the worker planted it):
    // every review starts from an empty packet.
    clear_findings(&env.reviews_dir, &env.spawn.run, &task.id, attempt.n)?;
    let withheld = match attempt.report.as_ref() {
        Some(report) if report.proofs.iter().any(|proof| is_image_path(proof)) => {
            let catalog = spawn::catalog_for(&env.spawn, &reviewer.agent);
            // Only a proof that is really there is withheld for want of eyes;
            // one that is missing altogether stays a finding.
            let root = real_dir(Path::new(&attempt.worktree));
            withheld_images(&report.proofs, reviewer.model.as_deref(), catalog.as_ref())
                .into_iter()
                .filter(|proof| resolve_proof(Path::new(&attempt.worktree), &root, proof).is_some())
                .collect()
        }
        _ => Vec::new(),
    };
    let (dir, head) = write_packet(env, task, attempt, &withheld)?;
    // The reviewer gets a disposable copy of the code to build and run. A copy
    // that cannot be made is a warning, not a refusal: the diff is still there.
    let copy = match make_copy(&env.spawn.ctx.root, &dir, &head) {
        Ok(path) => {
            seed_copy_build(env, task, &path);
            true
        }
        Err(err) => {
            eprintln!("warning: no review copy: {err}");
            false
        }
    };
    let brief_path = brief_path(&env.spawn.briefs_dir, &env.spawn.run, &task.id, attempt.n);
    let brief = ReviewBrief {
        task,
        run: &env.spawn.run,
        attempt: attempt.n,
        agent: &reviewer.agent,
        model: reviewer.model.as_deref(),
        dir: &dir.display().to_string(),
        degraded: reviewer.degraded,
        images_withheld: !withheld.is_empty(),
        prompt: Some(&prompt),
        copy,
    };
    spawn::write_brief(&brief_path, &render_review_brief(&brief))?;
    // Who reviews, and whether the review can be independent, is a recorded
    // fact before the reviewer exists: a refused event opens no tab, and
    // `shprd land` reads this instead of guessing it out of prose.
    let note = match (&reviewer.card_note, withheld.is_empty()) {
        (note, true) => note.clone(),
        (None, false) => Some(IMAGES_WITHHELD_NOTE.to_owned()),
        (Some(note), false) => Some(format!("{note}; {IMAGES_WITHHELD_NOTE}")),
    };
    entries.current = Some(entry_key(&reviewer.agent, reviewer.model.as_deref()));
    write_entries(&entries_file, &entries);
    env.spawn.ctx.commit(EventKind::ReviewRequested {
        task: task.id.clone(),
        attempt: attempt.n,
        reviewer: reviewer.agent.clone(),
        degraded: reviewer.degraded,
        note,
        head: Some(head),
    })?;
    let (_, tab) = open_reviewer(mux, env, &task.id, &reviewer, &dir, &brief, &brief_path)?;
    Ok(ReviewReport {
        task: task.id.clone(),
        attempt: attempt.n,
        agent: reviewer.agent,
        model: reviewer.model,
        degraded: reviewer.degraded,
        dir,
        brief: brief_path,
        tab,
    })
}

/// Sends a hand-in back before its review when its branch would clash with the
/// integration branch as it stands, so a clash never costs a review.
///
/// The trial merge runs when the review is asked for, before the packet, the
/// request or the tab exist. A clash is recorded exactly as a landing records
/// one (a failed `integrate` gate and a ledger note), so the planner redoes the
/// task without spending a round, and the review is refused with that reason.
/// A branch git cannot judge goes on to its review.
fn refuse_clashing_hand_in(
    env: &ReviewEnv<'_>,
    state: &shprd_core::state::RunState,
    task: &Task,
    attempt: &Attempt,
) -> Result<(), CliError> {
    let Some(run) = state.run.as_ref() else {
        return Ok(());
    };
    let Some((clashing, files)) = shprd_git::land::clash_before_review(
        &env.spawn.ctx.root,
        &run.integration_branch,
        &attempt.branch,
    ) else {
        return Ok(());
    };
    let head = shprd_git::git::Git::new(&env.spawn.ctx.root)
        .rev_parse(&attempt.branch)
        .unwrap_or_else(|_| attempt.branch.clone());
    let err = shprd_git::land::LandError::Conflict {
        commit: head,
        files,
        pr: None,
    };
    crate::cmd::land::record_conflict(env.spawn.ctx, task, &task.id, &clashing, &err)?;
    Err(CliError::Invalid(anyhow!(
        "{} No review was started.",
        crate::cmd::land::conflict_message(&task.id, &err)
    )))
}

/// `shprd agent review`: opens a reviewer on a task's latest attempt.
pub fn review_verb(ctx: &Ctx, args: &ReviewArgs, home: Option<&Path>) -> Result<(), CliError> {
    let mux = spawn::real_mux();
    let env = ReviewEnv::build(ctx, home)?;
    let request = ReviewRequest {
        task: args.task.clone(),
        degraded: args.degraded,
        again: args.again,
        recovery: None,
    };
    let report = review(&mux, &env, &request)?;
    if ctx.json {
        let value = json!({
            "task": report.task,
            "attempt": report.attempt,
            "agent": report.agent,
            "model": report.model,
            "degraded": report.degraded,
            "dir": report.dir.display().to_string(),
            "brief": report.brief.display().to_string(),
            "tab": report.tab,
        });
        println!("{value}");
        return Ok(());
    }
    println!("{}", report.dir.display());
    Ok(())
}

/// Starts the review of one task on the engine's behalf, as the tick does.
///
/// It is [`review`] with the verb's own arguments, so the service runs exactly
/// the code a person's `shprd agent review` runs. It returns one line for the
/// pass's report: which reviewer was started, and where.
pub fn review_for_tick(ctx: &Ctx, home: &Path, task: &str) -> Result<String, String> {
    start_review(ctx, home, task, false)
}

/// Closes the task's reviewer and starts a new review, as `--again` does.
///
/// It is what a stuck review's card runs when the person answers `review again`.
pub fn review_again_for_tick(ctx: &Ctx, home: &Path, task: &str) -> Result<String, String> {
    start_review(ctx, home, task, true)
}

/// What the reviewer of `task`'s `attempt` wrote, for the service's answers and
/// its "ready to land" card data; `None` when the file is absent or unreadable.
pub fn report_for_service(
    ctx: &Ctx,
    home: &Path,
    task: &str,
    attempt: u32,
) -> Option<shprd_core::review::ReviewReport> {
    let env = ReviewEnv::build(ctx, Some(home)).ok()?;
    let path = findings_path(&env.reviews_dir, &env.spawn.run, task, attempt);
    let bytes = std::fs::read(&path).ok()?;
    shprd_core::review::parse_report(&bytes, &path).ok()
}

/// One review start for the service: [`review`] with the verb's own arguments.
fn start_review(ctx: &Ctx, home: &Path, task: &str, again: bool) -> Result<String, String> {
    start_review_as(ctx, home, task, again, None)
}

/// [`start_review`], optionally as the engine's own retry or failover of a
/// review that failed to run.
fn start_review_as(
    ctx: &Ctx,
    home: &Path,
    task: &str,
    again: bool,
    recovery: Option<(shprd_core::review::Recovery, String)>,
) -> Result<String, String> {
    let mux = spawn::real_mux();
    let env = ReviewEnv::build(ctx, Some(home)).map_err(|err| err.to_string())?;
    // `review again` on a task whose review never started (every reviewer was
    // out of quota) is a plain review: there is no reviewer to close.
    let started = env
        .spawn
        .ctx
        .state()
        .ok()
        .and_then(|state| {
            state
                .tasks
                .get(task)
                .and_then(|found| found.attempts.last())
                .map(|attempt| !attempt.reviews.is_empty())
        })
        .unwrap_or(true);
    let request = ReviewRequest {
        task: task.to_string(),
        degraded: false,
        again: again && started,
        recovery,
    };
    let report = review(&mux, &env, &request).map_err(|err| err.to_string())?;
    Ok(format!(
        "started {} on {} in tab {}",
        report.agent,
        shprd_core::event::attempt_label(&report.task, report.attempt),
        report.tab
    ))
}

/// How long a program stays skipped when it is out of quota and printed no
/// time to come back: an hour for an allowance, ten minutes for a rate limit.
const QUOTA_COOLDOWN_MS: u64 = 60 * 60 * 1000;
/// The cooldown of a plain rate limit with no time printed.
const RATE_COOLDOWN_MS: u64 = 10 * 60 * 1000;

/// What a reviewer's pane says when its account cannot answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spent {
    /// `out of quota` or `rate-limited`, then the CLI's own phrase.
    pub reason: String,
    /// When the CLI said it comes back, ms since the epoch.
    pub reset_at_ms: Option<u64>,
    /// When the error that says so happened, when the reviewer's own record
    /// dates it (a pane has no date).
    pub evidence_at_ms: Option<u64>,
}

impl Spent {
    /// Whether `info` already holds this evidence: the program is on record as
    /// dry until a time after the error happened, so the error is the one that
    /// locked it out (or an older one), not a fresh failure. A reviewer
    /// left open with its error on screen is read again on every pass; without
    /// this it would lock the program out again each time its cooldown ends.
    fn already_counted(&self, info: Option<&shprd_core::state::AgentInfo>) -> bool {
        let (Some(at), Some(info)) = (self.evidence_at_ms, info) else {
            return false;
        };
        info.dry && info.dry_until_ms.is_some_and(|until| at < until)
    }
}

/// Reads a reviewer pane's bottom for an out-of-quota or rate-limit message.
///
/// Only the last few non-blank lines count, and never a line shprd or the
/// person typed: the short phrases the table holds (`quota`, `credit`) are
/// ordinary words in a diff, and a reviewer reads diffs. A pane whose agent is
/// still working is not read at all: a CLI that hit its limit has stopped.
pub fn spent_pane(patterns: &[String], screen: &str, working: bool, now_ms: u64) -> Option<Spent> {
    if working {
        return None;
    }
    let lines: Vec<&str> = screen
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let tail: Vec<&str> = lines[lines
        .len()
        .saturating_sub(shprd_watch::screen::VERDICT_LINES)..]
        .iter()
        .copied()
        .filter(|line| !shprd_watch::screen::is_echo(line))
        .collect();
    let text = tail.join("\n");
    let phrase = shprd_agents::exhausted::exhausted_pane(patterns, &text)?;
    let lowered = phrase.to_ascii_lowercase();
    let rate = lowered.contains("rate") || lowered.contains("429") || lowered.contains("many");
    // A message whose printed reset has passed is a stale screen, not a spent
    // account: it must not start a new cooldown.
    let printed = shprd_agents::exhausted::reset_at_ms(&text);
    if printed.is_some_and(|at| at <= now_ms) {
        return None;
    }
    let reset_at_ms = printed;
    let (state, cooldown) = if rate {
        ("rate-limited", RATE_COOLDOWN_MS)
    } else {
        ("out of quota", QUOTA_COOLDOWN_MS)
    };
    Some(Spent {
        reason: format!("{state}: {phrase}"),
        reset_at_ms: reset_at_ms.or(Some(now_ms + cooldown)),
        evidence_at_ms: None,
    })
}

/// What a reviewer's own record says when it ends on an allowance or a rate
/// limit: the account is spent whatever the pane shows, and the record's reset
/// time (when it names one) is when the reviewer may be asked again.
///
/// `None` for a working agent, for a cut of another kind, and for a cut whose
/// printed reset has already passed (a stale record, not a spent account).
pub fn spent_record(cut: &shprd_watch::records::Cut, working: bool, now_ms: u64) -> Option<Spent> {
    use shprd_watch::records::ErrorKind;
    if working {
        return None;
    }
    let (state, cooldown) = match cut.kind {
        ErrorKind::Quota => ("out of quota", QUOTA_COOLDOWN_MS),
        ErrorKind::RateLimit => ("rate-limited", RATE_COOLDOWN_MS),
        _ => return None,
    };
    if cut.resets_at_ms.is_some_and(|at| at <= now_ms) {
        return None;
    }
    Some(Spent {
        reason: format!("{state}: {}", cut.message.trim()),
        reset_at_ms: cut.resets_at_ms.or(Some(now_ms + cooldown)),
        evidence_at_ms: Some(cut.at_ms),
    })
}

/// Whether a second signal agrees with a spent pane: the reviewer's own record
/// ends on an allowance, rate-limit or sign-in error, or its quota probe says
/// the account is spent.
fn corroborates(
    record: Option<shprd_watch::records::ErrorKind>,
    quota: Option<shprd_agents::quota::QuotaState>,
) -> bool {
    use shprd_watch::records::ErrorKind;
    matches!(
        record,
        Some(ErrorKind::Quota | ErrorKind::RateLimit | ErrorKind::Auth)
    ) || quota == Some(shprd_agents::quota::QuotaState::Dry)
}

/// The quota probe's word on `program`, for a program that has one.
fn quota_state(program: &str, home: &Path, now_ms: u64) -> Option<shprd_agents::quota::QuotaState> {
    // A test never asks a real usage endpoint or the real keychain; the probe
    // caches its answer, so a phrase that stays on screen asks once per window.
    if cfg!(test) || !matches!(program, "claude" | "codex" | "kilo") {
        return None;
    }
    let mut ctx = shprd_agents::quota::ProbeContext::new(home.to_path_buf());
    ctx.now_ms = now_ms;
    Some(shprd_agents::quota::probe(program, &ctx).state)
}

/// When the review of `attempt` of `task` was requested, from the log: written
/// before the reviewer is spawned, so it is earlier than any session file the
/// reviewer's program makes, however slow the host is to name the tab.
fn request_time_ms(env: &ReviewEnv<'_>, task: &str, attempt: u32) -> Option<u64> {
    let state = env.spawn.ctx.state().ok()?;
    let found = state.tasks.get(task)?;
    let attempt = found
        .attempts
        .iter()
        .find(|candidate| candidate.n == attempt)?;
    attempt.reviews.last().map(|request| request.at_ms)
}

/// How long a reviewer's record must sit untouched before its last message is
/// taken for its final word.
const RECORD_SETTLE: Duration = Duration::from_secs(10);

/// [`RECORD_SETTLE`] in milliseconds.
fn settle_ms() -> u64 {
    u64::try_from(RECORD_SETTLE.as_millis()).unwrap_or(u64::MAX)
}

/// The text of the last thing a reviewer said, from its session record, when
/// the record has settled, looking from the newest session begun after the
/// request back to the oldest for one that holds a verdict. `None` when there is no record, it is still being
/// written, or it ends on something other than an assistant message.
fn last_reviewer_text(
    env: &ReviewEnv<'_>,
    spec: &HarnessSpec,
    dir: &Path,
    task: &str,
    attempt: u32,
    settled_host: bool,
) -> Option<String> {
    use shprd_agents::transcript::{Role, Transcript};
    // `settled_host`: the host says the reviewer stopped, so a non-empty
    // verdict followed by words is its final word (MA6).
    let extract = |text: &str| {
        if settled_host {
            shprd_core::review::extract_settled_verdict_json(text)
        } else {
            shprd_core::review::extract_verdict_json(text)
        }
    };
    // Only a session begun after this review was requested is its own. The
    // request time is the one `ReviewRequested` records, taken before the
    // reviewer is spawned: a CLI that makes its session file at start-up, while the host is
    // still naming the tab, began after it. The tab record's own time is the
    // fallback for a packet from before the request time was kept.
    let since_ms = request_time_ms(env, task, attempt).or_else(|| {
        std::fs::metadata(tab_record_path(
            &env.spawn.briefs_dir,
            &env.spawn.run,
            task,
            attempt,
        ))
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| u64::try_from(d.as_millis()).ok())
    });
    let sessions = Transcript::locate_all_since(
        &spec.transcript,
        &env.spawn.transcript_roots,
        &real_dir(dir),
        since_ms,
    );
    let mut newest = true;
    let mut fallback: Option<String> = None;
    for transcript in sessions {
        // A file's last write is its modification time; an OpenCode or Kilo
        // session's is the newest row of its database. A folder store says
        // nothing and is taken as settled; a file that cannot be read is not.
        let settled = match transcript.last_written_ms() {
            Some(at_ms) => {
                let now_ms = shprd_core::log::Clock::now_ms(&shprd_core::log::SystemClock);
                now_ms.saturating_sub(at_ms) >= settle_ms()
            }
            None => transcript.is_folder_store(),
        };
        // The newest session still being written is the reviewer's live one:
        // its final word is not in yet, and an older one is not its answer.
        if !settled && newest {
            return None;
        }
        newest = false;
        if !settled {
            continue;
        }
        let Ok(page) = transcript.read_tail() else {
            continue;
        };
        let Some(last) = page.messages.iter().rev().find(|message| {
            message.role != Role::News
                && !(message.text.trim().is_empty() && message.tools.is_empty())
        }) else {
            continue;
        };
        if last.role == Role::Assistant && extract(&last.text).is_some() {
            return Some(last.text.clone());
        }
        // The newest session said no verdict: it is the answer unless an older
        // one holds one, so keep its text as the fallback.
        if fallback.is_none() && last.role == Role::Assistant {
            fallback = Some(last.text.clone());
        }
    }
    fallback
}

/// Takes the verdict a reviewer said in its last message and writes it as the
/// packet's `findings.json`, with `findings.collected` beside it naming where it
/// came from. True when it wrote a verdict.
///
/// A pi reviewer in read-only mode has no tool that writes a file; the engine
/// writes the verdict it said instead, and records that it did. OpenCode and
/// Kilo reviewers write `findings.json` themselves (checked live in SHP-122),
/// and this is their fallback when one only says its verdict: their session
/// record is their program's database, read the same way.
fn collect_verdict(
    env: &ReviewEnv<'_>,
    task: &str,
    attempt: u32,
    text: &str,
    settled_host: bool,
) -> bool {
    let json = if settled_host {
        shprd_core::review::extract_settled_verdict_json(text)
    } else {
        shprd_core::review::extract_verdict_json(text)
    };
    let Some(json) = json else {
        return false;
    };
    let dir = packet_dir(&env.reviews_dir, &env.spawn.run, task, attempt);
    let target = dir.join("findings.json");
    let staged = dir.join("findings.json.collecting");
    if write_file(&staged, &json).is_err() || std::fs::rename(&staged, &target).is_err() {
        let _ = std::fs::remove_file(&staged);
        return false;
    }
    let _ = write_file(
        &dir.join("findings.collected"),
        "the engine wrote findings.json from the reviewer's last message in its session record: \
         the reviewer had no tool that writes it\n",
    );
    eprintln!("note: {task}: the engine collected the reviewer's verdict from its session record");
    true
}

/// What a reviewer with no `findings.json` has done: its verdict is collected
/// from its record when it said one, and it has ended when it said none.
///
/// `gone` says the reviewer's tab is closed. A reviewer that merely sits idle
/// is judged only when its record shows it said something last; a program with
/// no record to read is left to the clock.
fn reviewer_ended(
    env: &ReviewEnv<'_>,
    task: &str,
    attempt: u32,
    reviewer: &str,
    gone: bool,
) -> Option<shprd_core::review::ReviewSwitch> {
    let program = env
        .spawn
        .programs
        .iter()
        .find(|program| program.spec.id == reviewer)?;
    let dir = packet_dir(&env.reviews_dir, &env.spawn.run, task, attempt);
    let mut cut_off = false;
    match last_reviewer_text(env, &program.spec, &dir, task, attempt, true) {
        Some(text) => {
            if collect_verdict(env, task, attempt, &text, true) {
                return None;
            }
            cut_off = shprd_core::review::verdict_cut_off(&text);
        }
        // Idle with nothing in its record: not started, or a program whose
        // record cannot be read. Only a vanished tab is an ended review.
        None if !gone => return None,
        None => {}
    }
    Some(shprd_core::review::ReviewSwitch::Ended {
        task: task.to_owned(),
        attempt,
        reviewer: reviewer.to_owned(),
        cut_off,
    })
}

/// One pass over the reviewers that are out: a reviewer whose account is spent
/// is stopped, its program is remembered as dry, and the review starts again on
/// the next reviewer in the settings list, with no question to anyone.
///
/// A task with no reviewer left is reported so the caller puts one plain card in
/// front of the person; everything else a pass finds is left alone.
pub fn switch_exhausted(
    mux: &dyn Host,
    ctx: &Ctx,
    home: &Path,
) -> Vec<shprd_core::review::ReviewSwitch> {
    let out = Vec::new();
    let Ok(state) = ctx.state() else {
        return out;
    };
    let now_ms = shprd_core::log::Clock::now_ms(&shprd_core::log::SystemClock);
    let waiting: Vec<(String, u32, String)> = state
        .tasks
        .values()
        .filter_map(|task| {
            let attempt = shprd_core::tick::awaiting_verdict(task)?;
            let request = task.latest_attempt()?.reviews.last()?;
            Some((task.id.clone(), attempt, request.reviewer.clone()))
        })
        .collect();
    if waiting.is_empty() {
        return out;
    }
    let Ok(env) = ReviewEnv::build(ctx, Some(home)) else {
        return out;
    };
    switch_exhausted_in(mux, ctx, home, &env, &state, waiting, now_ms)
}

/// What the tick does before it raises a card for a review that has been out
/// past the stuck threshold: a reviewer still working, or whose pane still
/// changes, is alive and raises nothing; one that is gone, or idle with no
/// verdict, is started again by shprd itself (the same retry-then-failover as
/// any failed run), with no card. Only a reviewer that cannot be started again
/// is [`StuckVerdict::Dead`](shprd_server::StuckVerdict::Dead), and that is the
/// card the coordinator is told about.
///
/// `seen` is the pane hash last seen per `<task>-a<attempt>`: output that
/// differs from it is a reviewer making progress even when the host calls it
/// idle (a program the host cannot read the state of).
pub fn probe_stuck(
    mux: &dyn Host,
    ctx: &Ctx,
    home: &Path,
    (task, attempt, reviewer): (&str, u32, &str),
    seen: &std::sync::Mutex<std::collections::BTreeMap<String, u64>>,
) -> shprd_server::StuckVerdict {
    use shprd_server::StuckVerdict;
    let Ok(env) = ReviewEnv::build(ctx, Some(home)) else {
        return StuckVerdict::Alive;
    };
    probe_stuck_in(mux, ctx, home, &env, (task, attempt, reviewer), seen)
}

/// The body of [`probe_stuck`] over an already built environment.
fn probe_stuck_in(
    mux: &dyn Host,
    ctx: &Ctx,
    home: &Path,
    env: &ReviewEnv<'_>,
    (task, attempt, reviewer): (&str, u32, &str),
    seen: &std::sync::Mutex<std::collections::BTreeMap<String, u64>>,
) -> shprd_server::StuckVerdict {
    use shprd_server::StuckVerdict;
    use std::hash::{Hash, Hasher};
    // A verdict on its way is not a reviewer to restart.
    if findings_path(&env.reviews_dir, &env.spawn.run, task, attempt).exists() {
        return StuckVerdict::Alive;
    }
    let tab = std::fs::read_to_string(tab_record_path(
        &env.spawn.briefs_dir,
        &env.spawn.run,
        task,
        attempt,
    ));
    // No tab record, or a host that answered without the tab: the reviewer is
    // gone. A host that failed to answer says nothing.
    let pane = match tab {
        Ok(tab) => match crate::cmd::watch::pane_for(mux, &env.spawn, tab.trim()) {
            Ok(Some(pane)) => Some(pane),
            Ok(None) => None,
            Err(_) => return StuckVerdict::Alive,
        },
        Err(_) => None,
    };
    if let Some(pane) = &pane {
        let (Ok(screen), Ok(state)) = (
            mux.read(pane, shprd_watch::screen::WINDOW_LINES),
            mux.agent_state(pane),
        ) else {
            return StuckVerdict::Alive;
        };
        if state == shprd_mux::AgentState::Working {
            return StuckVerdict::Alive;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        screen.hash(&mut hasher);
        let now = hasher.finish();
        let key = format!("{task}-a{attempt}");
        let changed = match seen.lock() {
            Ok(mut seen) => seen.insert(key, now).is_none_or(|before| before != now),
            Err(_) => true,
        };
        if changed {
            return StuckVerdict::Alive;
        }
    }
    // Gone, or idle and unchanged: a verdict in its record is collected (the
    // review is no longer stuck); otherwise it is started again once.
    let Some(ended) = reviewer_ended(env, task, attempt, reviewer, true) else {
        return StuckVerdict::Alive;
    };
    match recover_ended(ctx, home, ended, false) {
        Some(shprd_core::review::ReviewSwitch::Switched { .. }) => StuckVerdict::Restarted,
        _ => StuckVerdict::Dead,
    }
}

/// A review that failed to run (it did not start, its verdict was cut off or
/// unreadable, or the reviewer ended with none) is started again by the engine:
/// the same reviewer once, then the next program in the settings list. Neither
/// is a review round and neither is a card; only a review with nobody left to
/// try comes back as the `Ended` the caller raises a card for.
fn recover_ended(
    ctx: &Ctx,
    home: &Path,
    ended: shprd_core::review::ReviewSwitch,
    provider_error: bool,
) -> Option<shprd_core::review::ReviewSwitch> {
    use shprd_core::review::ReviewSwitch;
    let ReviewSwitch::Ended {
        task,
        cut_off,
        reviewer,
        ..
    } = &ended
    else {
        return Some(ended);
    };
    let reviews = match ctx.state() {
        Ok(state) => state.tasks.get(task)?.latest_attempt()?.reviews.clone(),
        Err(_) => return Some(ended),
    };
    // A provider that answered with an error (a 429, an overload) would answer
    // the same way again: the review moves to the next entry, never a retry.
    let step = if provider_error {
        quota_recovery(&reviews, reviewer.split('/').next().unwrap_or(reviewer))
    } else {
        shprd_core::review::next_recovery(&reviews)
    };
    let reason = if provider_error {
        "had a provider error"
    } else if *cut_off {
        "its verdict was cut off"
    } else {
        "it finished without a verdict"
    };
    let reason = format!("{reviewer} {reason}");
    match restart_failed(ctx, home, task, reviewer, step, &reason) {
        Ok(_) => {
            let line = ctx
                .state()
                .ok()
                .and_then(|state| {
                    state
                        .tasks
                        .get(task)?
                        .latest_attempt()?
                        .reviews
                        .last()?
                        .note
                        .clone()
                })
                .unwrap_or_else(|| format!("{reviewer} failed to review; the review moved on"));
            Some(ReviewSwitch::Switched {
                task: task.clone(),
                line,
            })
        }
        Err(message) => {
            if !message.contains(NO_REVIEWER_LEFT) {
                eprintln!("warning: could not start {task}'s review again: {message}");
            }
            Some(ended)
        }
    }
}

/// Starts the review again for `step`. A retry that cannot start (the tab or
/// the packet failed) counts as the one retry spent and goes straight to the
/// next program, so a start failure never waits on a card.
fn restart_failed(
    ctx: &Ctx,
    home: &Path,
    task: &str,
    reviewer: &str,
    step: shprd_core::review::Recovery,
    reason: &str,
) -> Result<String, String> {
    use shprd_core::review::Recovery;
    let retried = matches!(step, Recovery::Retry);
    match start_review_as(ctx, home, task, true, Some((step, reason.to_owned()))) {
        Err(message) if retried && !message.contains(NO_REVIEWER_LEFT) => {
            let program = reviewer.split('/').next().unwrap_or(reviewer).to_owned();
            eprintln!("note: {task}: could not start {reviewer} again ({message}); failing over");
            start_review_as(
                ctx,
                home,
                task,
                true,
                Some((
                    Recovery::Failover {
                        tried: vec![program],
                    },
                    format!("{reason} and it could not start again"),
                )),
            )
        }
        other => other,
    }
}

/// The step for a review whose reviewer hit a spent account or limit: always
/// the next program, never the same one again, with the spent program among
/// those skipped (and any this review's earlier recovery already tried).
fn quota_recovery(
    reviews: &[shprd_core::state::ReviewRequest],
    program: &str,
) -> shprd_core::review::Recovery {
    let mut tried = match shprd_core::review::next_recovery(reviews) {
        shprd_core::review::Recovery::Failover { tried } => tried,
        shprd_core::review::Recovery::Retry => Vec::new(),
    };
    if !tried.iter().any(|name| name == program) {
        tried.push(program.to_owned());
    }
    shprd_core::review::Recovery::Failover { tried }
}

/// Closes the reviewer tab of `task` attempt `attempt` and drops its record.
fn close_dead_reviewer(mux: &dyn Host, env: &ReviewEnv<'_>, task: &str, attempt: u32) {
    let record = tab_record_path(&env.spawn.briefs_dir, &env.spawn.run, task, attempt);
    if let Ok(tab) = std::fs::read_to_string(&record) {
        spawn::close_tab(mux, &shprd_mux::TabId::new(tab.trim()));
    }
    let _ = std::fs::remove_file(&record);
}

/// The body of [`switch_exhausted`] over an already built environment and the
/// reviews it found waiting.
fn switch_exhausted_in(
    mux: &dyn Host,
    ctx: &Ctx,
    home: &Path,
    env: &ReviewEnv<'_>,
    state: &shprd_core::state::RunState,
    waiting: Vec<(String, u32, String)>,
    now_ms: u64,
) -> Vec<shprd_core::review::ReviewSwitch> {
    use shprd_core::review::ReviewSwitch;
    let mut out = Vec::new();
    for (task, attempt, reviewer) in waiting {
        // A verdict on its way is not a reviewer to move.
        let findings = findings_path(&env.reviews_dir, &env.spawn.run, &task, attempt);
        if findings.exists() {
            continue;
        }
        // A review that already has its stuck card is still waited on: its
        // verdict is collected from the reviewer's record whatever its pane
        // says, and the gate it records closes the card.
        if shprd_core::review::stuck_card_open(state, &task)
            && let Some(program) = env
                .spawn
                .programs
                .iter()
                .find(|program| program.spec.id == reviewer)
        {
            let dir = packet_dir(&env.reviews_dir, &env.spawn.run, &task, attempt);
            // The card does not make a working reviewer's interim message its
            // verdict: the host must say it stopped (Idle or Done), or that
            // its tab is gone.
            let stopped = match std::fs::read_to_string(tab_record_path(
                &env.spawn.briefs_dir,
                &env.spawn.run,
                &task,
                attempt,
            )) {
                Ok(tab) => match crate::cmd::watch::pane_for(mux, &env.spawn, tab.trim()) {
                    Ok(Some(pane)) => matches!(
                        mux.agent_state(&pane),
                        Ok(shprd_mux::AgentState::Idle | shprd_mux::AgentState::Done)
                    ),
                    Ok(None) => true,
                    Err(_) => false,
                },
                // No tab record: there is no live reviewer to wait for.
                Err(_) => true,
            };
            if stopped
                && let Some(text) =
                    last_reviewer_text(env, &program.spec, &dir, &task, attempt, false)
                && collect_verdict(env, &task, attempt, &text, false)
            {
                continue;
            }
        }
        let Ok(tab) = std::fs::read_to_string(tab_record_path(
            &env.spawn.briefs_dir,
            &env.spawn.run,
            &task,
            attempt,
        )) else {
            continue;
        };
        let pane = match crate::cmd::watch::pane_for(mux, &env.spawn, tab.trim()) {
            Ok(Some(pane)) => pane,
            // Only a host that answered without the tab says the reviewer is
            // gone; one that failed to answer says nothing.
            Ok(None) => {
                if let Some(ended) = reviewer_ended(env, &task, attempt, &reviewer, true) {
                    out.extend(recover_ended(ctx, home, ended, false));
                }
                continue;
            }
            Err(_) => continue,
        };
        let (Ok(screen), Ok(agent_state)) = (
            mux.read(&pane, shprd_watch::screen::WINDOW_LINES),
            mux.agent_state(&pane),
        ) else {
            continue;
        };
        let patterns = env
            .spawn
            .programs
            .iter()
            .find(|program| program.spec.id == reviewer)
            .map(|program| program.spec.dry_patterns.clone())
            .unwrap_or_default();
        let working = agent_state == shprd_mux::AgentState::Working;
        // The pane's words are one signal; a reviewer that ends its turn with
        // "the change adds a rate limit" is not out of anything. Its program is
        // only stopped and remembered as dry when its own record or its quota
        // probe says so too (A50).
        let program = shprd_watch::fallback::program_of(&reviewer);
        let packet = packet_dir(&env.reviews_dir, &env.spawn.run, &task, attempt);
        let roots = &env.spawn.transcript_roots;
        // Only a session begun after the request is this reviewer's (MA7).
        let cut = shprd_watch::records::locate::cut_since(
            program,
            roots,
            &real_dir(&packet),
            request_time_ms(env, &task, attempt),
        );
        // The record decides first: Claude's own words ("You've hit your 5-hour
        // limit · resets 1:30am (Asia/Saigon)") match no pane phrase, and the
        // record has the reset (NA6). The pane is read only when the record
        // says nothing, and then still wants a second signal (A50).
        let spent = cut
            .as_ref()
            .and_then(|cut| spent_record(cut, working, now_ms))
            .or_else(|| {
                spent_pane(&patterns, &screen, working, now_ms).filter(|_| {
                    let record = cut.as_ref().map(|cut| cut.kind);
                    // The probe (a network call) only when the record says nothing.
                    corroborates(record, None)
                        || corroborates(record, quota_state(program, &roots.home, now_ms))
                })
            });
        let Some(spent) = spent else {
            // A reviewer that stopped without a verdict is not hung: it is
            // finished, and a card says so at once.
            if matches!(
                agent_state,
                shprd_mux::AgentState::Idle | shprd_mux::AgentState::Done
            ) {
                // A provider that erred (5xx, overloaded, network, a 429 that
                // reads as one) is a failed run: the next entry, no retry.
                let provider_error = cut
                    .as_ref()
                    .is_some_and(|cut| cut.kind == shprd_watch::records::ErrorKind::Overloaded);
                if provider_error && !findings.exists() {
                    out.extend(recover_ended(
                        ctx,
                        home,
                        shprd_core::review::ReviewSwitch::Ended {
                            task: task.clone(),
                            attempt,
                            reviewer: reviewer.clone(),
                            cut_off: false,
                        },
                        true,
                    ));
                } else if let Some(ended) = reviewer_ended(env, &task, attempt, &reviewer, false) {
                    out.extend(recover_ended(ctx, home, ended, false));
                }
            } else if agent_state == shprd_mux::AgentState::Unknown
                && let Some(program) = env
                    .spawn
                    .programs
                    .iter()
                    .find(|program| program.spec.id == reviewer)
                && let Some(text) = last_reviewer_text(
                    env,
                    &program.spec,
                    &packet_dir(&env.reviews_dir, &env.spawn.run, &task, attempt),
                    &task,
                    attempt,
                    false,
                )
            {
                // The host cannot tell what an open pane is doing (it cannot read
                // pi's), so the pane never reports `Idle`. The reviewer's own
                // record is the signal then: its last message, untouched past
                // the settle window, is a clean verdict, so it is its final word
                // and is collected without waiting for the pane to exit. Only a
                // whole verdict counts here (`settled_host` false): a verdict
                // followed by words may be an interim message.
                collect_verdict(env, &task, attempt, &text, false);
            }
            continue;
        };
        // A spent account or limit moves the review to the next program at
        // once: a retry on the same one would hit the same limit. The program
        // is marked dry so no later choice lands on it before it resets.
        let program_name = reviewer.split('/').next().unwrap_or(&reviewer).to_owned();
        let step = quota_recovery(
            state
                .tasks
                .get(&task)
                .and_then(|found| found.latest_attempt())
                .map_or(&[][..], |found| found.reviews.as_slice()),
            &program_name,
        );
        let failing_over = matches!(step, shprd_core::review::Recovery::Failover { .. });
        let already = state
            .agents
            .get(&reviewer)
            .is_some_and(|info| info.dry && info.dry_until_ms.is_none_or(|until| until > now_ms));
        // Evidence the program's dry window already holds is not a new failure.
        let counted = spent.already_counted(state.agents.get(&reviewer));
        // A program listed more than once (another model) is not marked dry as a
        // whole: its next entry is tried, and this entry is skipped by itself.
        let listed = std::iter::once(env.reviewer.agent())
            .flatten()
            .chain(
                env.reviewer
                    .fallbacks
                    .iter()
                    .map(|line| line.agent.as_str()),
            )
            .filter(|name| *name == program_name)
            .count();
        if failing_over
            && listed <= 1
            && !already
            && !counted
            && let Err(err) = ctx.commit(EventKind::Dry {
                agent: reviewer.clone(),
                reason: spent.reason.clone(),
                reset_at_ms: spent.reset_at_ms,
            })
        {
            eprintln!("warning: could not record that {reviewer} is dry: {err}");
            continue;
        }
        let reason = DryProgram {
            agent: reviewer.clone(),
            reason: spent.reason.clone(),
            until_ms: spent.reset_at_ms,
        }
        .sentence();
        match restart_failed(ctx, home, &task, &reviewer, step, &reason) {
            Ok(_) => {
                let line = ctx
                    .state()
                    .ok()
                    .and_then(|state| {
                        state
                            .tasks
                            .get(&task)?
                            .latest_attempt()?
                            .reviews
                            .last()?
                            .note
                            .clone()
                    })
                    .unwrap_or_else(|| format!("{reviewer} is out of quota; the review moved on"));
                out.push(ReviewSwitch::Switched { task, line });
            }
            Err(message) if message.contains(NO_REVIEWER_LEFT) => {
                // The dead reviewer's tab stays open when nobody takes over,
                // with its error on screen: close it and forget it, so it is
                // never read again as fresh evidence.
                close_dead_reviewer(mux, env, &task, attempt);
                let why = message
                    .split_once(": ")
                    .map_or(message.as_str(), |(_, rest)| rest)
                    .to_owned();
                out.push(ReviewSwitch::NoneLeft { task, attempt, why });
            }
            Err(message) => eprintln!("warning: could not move {task}'s review: {message}"),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    #[test]
    fn proof_files_are_copied_into_the_packet() {
        let dir = TempDir::new().unwrap();
        let tree = dir.path().join("wt");
        std::fs::create_dir_all(tree.join(".shprd/proof")).unwrap();
        std::fs::write(tree.join(".shprd/proof/run.txt"), "ok 9 passed").unwrap();
        let packet = dir.path().join("packet");
        std::fs::create_dir(&packet).unwrap();
        let copies = copy_proofs(
            &tree,
            &[
                ".shprd/proof/run.txt".to_string(),
                ".shprd/proof/missing.txt".to_string(),
                "../outside.txt".to_string(),
            ],
            &packet,
        );
        let first = copies[0].1.clone().expect("the first proof is copied");
        assert_eq!(
            std::fs::read_to_string(packet.join(&first)).unwrap(),
            "ok 9 passed"
        );
        assert_eq!(copies[1].1, None, "a missing file is reported");
        assert_eq!(copies[2].1, None, "a path outside the worktree is refused");
        let text = proof_section(&copies);
        assert!(text.contains(&format!("`.shprd/proof/run.txt` is at `{first}`")));
        assert!(text.contains("`.shprd/proof/missing.txt` could not be copied"));
    }

    #[test]
    fn only_images_and_notes_under_a_proof_folder_reach_the_packet() {
        let dir = TempDir::new().unwrap();
        let tree = dir.path().join("wt");
        std::fs::create_dir_all(tree.join(".shprd/proof")).unwrap();
        std::fs::create_dir_all(tree.join("proof")).unwrap();
        std::fs::create_dir_all(tree.join("src")).unwrap();
        for file in [
            ".shprd/proof/a.md",
            "proof/b.txt",
            ".shprd/proof/c.json",
            ".shprd/proof/d.diff",
            "src/notes.txt",
            "src/shot.png",
            "README.md",
        ] {
            std::fs::write(tree.join(file), "x").unwrap();
        }
        let packet = dir.path().join("packet");
        std::fs::create_dir(&packet).unwrap();
        let named: Vec<String> = [
            ".shprd/proof/a.md",
            "proof/b.txt",
            ".shprd/proof/c.json",
            ".shprd/proof/d.diff",
            "src/notes.txt",
            "src/shot.png",
            "README.md",
        ]
        .map(String::from)
        .to_vec();
        let copies = copy_proofs(&tree, &named, &packet);
        let copied: Vec<bool> = copies.iter().map(|(_, copy)| copy.is_some()).collect();
        assert_eq!(copied, [true, true, false, false, false, false, false]);
        let text = proof_section(&copies);
        assert!(text.contains("`src/notes.txt` could not be copied"));
        assert!(text.contains("not under the worktree's proof/ or .shprd/proof/ folder"));
    }

    /// A full-window retina screenshot is commonly 3 to 8 MB: it was dropped
    /// with a message that did not say why, so the reviewer went without the one
    /// artifact a UI task owes. A picture is now copied downscaled instead.
    #[test]
    fn a_large_image_proof_is_copied_downscaled() {
        let dir = TempDir::new().unwrap();
        let tree = dir.path().join("wt");
        std::fs::create_dir_all(tree.join(".shprd/proof")).unwrap();
        // A screenshot-sized picture, which weighs megabytes as a PNG.
        let mut pixels = image::RgbaImage::new(4000, 2500);
        for (x, y, pixel) in pixels.enumerate_pixels_mut() {
            *pixel = image::Rgba([(x % 256) as u8, (y % 256) as u8, 200, 255]);
        }
        let shot = tree.join(".shprd/proof/window.png");
        image::DynamicImage::ImageRgba8(pixels)
            .save_with_format(&shot, image::ImageFormat::Png)
            .unwrap();
        let packet = dir.path().join("packet");
        std::fs::create_dir(&packet).unwrap();
        let copies = copy_proofs(&tree, &[".shprd/proof/window.png".to_string()], &packet);
        let copy = copies[0].1.clone().expect("the screenshot is copied");
        let copied = image::open(packet.join(&copy)).expect("the copy is a picture");
        assert_eq!(
            (copied.width(), copied.height()),
            (PROOF_IMAGE_SIDE, 1000),
            "the copy is downscaled, not dropped"
        );
        assert!(
            std::fs::metadata(packet.join(&copy)).unwrap().len() < 2 * 1024 * 1024,
            "the copy is small enough to send"
        );
    }

    /// A secret is never a proof: the hand-in refuses one, and a packet never
    /// copies one to a reviewer.
    #[test]
    fn a_proof_that_is_not_a_picture_or_text_is_refused() {
        assert!(!shprd_core::event::is_proof_file(".shprd/proof/.env"));
        assert!(!shprd_core::event::is_proof_file(".shprd/proof/key.pem"));
        assert!(!shprd_core::event::is_proof_file(".shprd/proof/out.bin"));
        assert!(shprd_core::event::is_proof_file(".shprd/proof/shot.png"));
        assert!(shprd_core::event::is_proof_file(".shprd/proof/tests.txt"));
        assert!(shprd_core::event::is_proof_file(".shprd/proof/diff.diff"));
    }

    #[test]
    fn a_packet_folder_is_named_by_where_it_really_is() {
        let dir = TempDir::new().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(real_dir(&link), real.canonicalize().unwrap());
        // A folder that is not there yet is left as it was named.
        let missing = dir.path().join("missing");
        assert_eq!(real_dir(&missing), missing);
    }

    use std::collections::BTreeMap;
    use std::process::Command;
    use std::time::{Duration, SystemTime};

    use shprd_core::config::{ConfigLayer, Skills};
    use shprd_core::event::{Actor, ReviewSource};
    use shprd_core::settings::{File, Loaded, Source as LayerSource};
    use shprd_git::worktree::Layout;
    use shprd_mux::fake::{Call, FakeMux};
    use shprd_mux::{AgentState, PaneId};
    use tempfile::TempDir;

    use super::*;

    /// Runs one git command in `dir`, failing the test when it does.
    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap_or_else(|err| panic!("git {args:?} failed: {err}"));
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    /// A harness spec for a fake CLI from `vendor`: the tests record the launch,
    /// never run it, so `interactive` is the harmless `sh`.
    fn fake_spec(id: &str, vendor: &str) -> HarnessSpec {
        fake_model_spec(id, vendor, false, false)
    }

    /// A fake CLI that takes its brief as a system prompt, the way pi and
    /// claude do: the brief arrives as a file, so a review must still deliver a
    /// first turn or the CLI sits idle.
    fn fake_prompt_spec(id: &str, vendor: &str) -> HarnessSpec {
        fake_spec_text(
            id,
            vendor,
            false,
            false,
            "system_prompt_args = [\"--system-prompt\", \"{prompt_file}\"]\n",
        )
    }

    /// The reviewer role a test builds from an old one-word agent string.
    fn reviewer_role(reviewer: Option<&str>) -> ReviewerRole {
        reviewer
            .map(|written| ReviewerRole::written(written, None))
            .unwrap_or_default()
    }

    /// The reviewer role a settings document resolves to.
    fn settings_reviewer(text: &str) -> ReviewerRole {
        let mut loaded = Loaded::default();
        loaded.file = File::parse(text).unwrap_or_else(|err| panic!("{err}"));
        ReviewerRole::resolved(
            &loaded
                .resolve(None)
                .role(REVIEWER_ROLE)
                .unwrap_or_else(|| panic!("the reviewer role is missing")),
        )
    }

    /// The reviewer role a pre-M9 `config.toml` resolves to.
    fn legacy_reviewer(config: &str) -> ReviewerRole {
        let layer: ConfigLayer = toml::from_str(config).unwrap_or_else(|err| panic!("{err}"));
        let mut loaded = Loaded::default();
        loaded.file.legacy = layer.settings_projection();
        ReviewerRole::resolved(
            &loaded
                .resolve(None)
                .role(REVIEWER_ROLE)
                .unwrap_or_else(|| panic!("the reviewer role is missing")),
        )
    }

    /// A fake CLI that runs other vendors' models, when `multi_model` says so,
    /// and wants the provider in the model name when `provider_qualified` does.
    fn fake_model_spec(
        id: &str,
        vendor: &str,
        multi_model: bool,
        provider_qualified: bool,
    ) -> HarnessSpec {
        fake_spec_text(id, vendor, multi_model, provider_qualified, "")
    }

    /// One fake CLI spec, with `launch_extra` added to its `[launch]` block.
    fn fake_spec_text(
        id: &str,
        vendor: &str,
        multi_model: bool,
        provider_qualified: bool,
        launch_extra: &str,
    ) -> HarnessSpec {
        let text = format!(
            r#"
id = "{id}"
name = "Fake {id}"
vendor = "{vendor}"
multi_model = {multi_model}
verified_version = "1.0.0"
dry_patterns = []

[detect]
binary = "{id}"
version_args = ["--version"]
signin_hint = "fake"
signin_args = []

[launch]
interactive = ["sh"]
model_args = ["--model", "{{model}}"]
effort_args = ["--effort", "{{effort}}"]
{launch_extra}verified = false

[permissions]
default = "manual"
full = "full"
readonly = "read-only"
modes = [
  {{ id = "manual", label = "Manual", args = [] }},
  {{ id = "read-only", label = "Read only", args = ["--mode", "read-only"] }},
  {{ id = "full", label = "Full", args = ["--mode", "full"] }},
]

[models]
provider_qualified = {provider_qualified}

[records]
kind = "jsonl"
location = "~/.fake/{{session}}.jsonl"
errors = "fake"
verified = true

[quota]
source = "none"

[skills]
home_dirs = []
project_dirs = []
"#
        );
        toml::from_str::<HarnessSpec>(&text)
            .unwrap_or_else(|err| panic!("the test spec is invalid: {err}"))
    }

    /// A repository with the integration branch, a task branch one commit ahead
    /// of it, a started run and one completed attempt, plus a home directory.
    struct Scratch {
        repo: TempDir,
        home: TempDir,
    }

    impl Scratch {
        fn new() -> Scratch {
            let repo = TempDir::new().unwrap_or_else(|err| panic!("{err}"));
            let home = TempDir::new().unwrap_or_else(|err| panic!("{err}"));
            let root = repo.path();
            git(root, &["init", "-q", "-b", "main"]);
            std::fs::write(root.join("README.md"), "scratch\n").unwrap();
            git(root, &["add", "."]);
            git(root, &["commit", "-q", "-m", "first"]);
            git(root, &["branch", "integration/m4"]);
            git(root, &["checkout", "-q", "-b", "feature/t1"]);
            std::fs::write(root.join("README.md"), "scratch\nand the change\n").unwrap();
            git(root, &["commit", "-q", "-a", "-m", "t1 work"]);
            git(root, &["checkout", "-q", "main"]);
            Scratch { repo, home }
        }

        fn root(&self) -> &Path {
            self.repo.path()
        }

        /// The repo's directory name, which the workspace name uses.
        fn repo_name(&self) -> String {
            self.root()
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        }

        /// A context with a started run and one completed attempt at `T1`.
        fn ctx(&self) -> Ctx {
            let ctx = Ctx::new(self.root().to_path_buf(), Actor::Human, false, true);
            ctx.commit(EventKind::RunStarted {
                run_id: "t1".to_string(),
                repo: self.root().display().to_string(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m4".to_string(),
            })
            .unwrap_or_else(|err| panic!("{err}"));
            ctx.commit(EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "Make review real".to_string(),
                scope: vec!["README.md".to_string()],
                acceptance: vec!["the diff is reviewed".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            })
            .unwrap_or_else(|err| panic!("{err}"));
            ctx
        }

        /// Records the attempt `git` describes: `sh` worked on `feature/t1`.
        fn reported(&self, ctx: &Ctx) {
            self.reported_as(ctx, "sh");
        }

        /// Records one completed attempt whose worker was `agent`.
        fn reported_as(&self, ctx: &Ctx, agent: &str) {
            self.reported_with(ctx, agent, None);
        }

        /// Records one completed attempt whose worker ran `model`.
        fn reported_with(&self, ctx: &Ctx, agent: &str, model: Option<&str>) {
            ctx.commit(EventKind::Spawned {
                task: "T1".to_string(),
                attempt: 1,
                agent: agent.to_string(),
                model: model.map(str::to_owned),
                worktree: "/tmp/wt/T1".to_string(),
                branch: "feature/t1".to_string(),
            })
            .unwrap_or_else(|err| panic!("{err}"));
            ctx.commit(EventKind::Reported {
                task: "T1".to_string(),
                attempt: 1,
                status: ReportStatus::Completed,
                summary: "made it real".to_string(),
                tests: vec!["cargo test".to_string()],
                checks: vec![shprd_core::event::CheckReport::passed(
                    "tests",
                    "cargo test",
                )],
                changed_paths: vec!["README.md".to_string()],
                commit: None,
                skills_used: Vec::new(),
                proofs: Vec::new(),
            })
            .unwrap_or_else(|err| panic!("{err}"));
        }

        /// The environment a review runs in, with three fake CLIs: two from one
        /// vendor and one from another.
        fn review_env<'a>(&self, ctx: &'a Ctx, reviewer: Option<&str>) -> ReviewEnv<'a> {
            self.review_env_with(
                ctx,
                reviewer,
                vec![
                    Program {
                        spec: fake_spec("sh", "pi"),
                        installed: true,
                    },
                    Program {
                        spec: fake_spec("pi", "pi"),
                        installed: true,
                    },
                    Program {
                        spec: fake_spec("codex", "openai"),
                        installed: true,
                    },
                ],
            )
        }

        /// The environment a review runs in, with the programs it should see.
        fn review_env_with<'a>(
            &self,
            ctx: &'a Ctx,
            reviewer: Option<&str>,
            programs: Vec<Program>,
        ) -> ReviewEnv<'a> {
            let mut base_env = BTreeMap::new();
            base_env.insert("GH_TOKEN".to_string(), "secret".to_string());
            base_env.insert("PATH".to_string(), "/usr/bin".to_string());
            let transcript_roots = shprd_agents::transcript::Roots::for_launch(&base_env);
            ReviewEnv {
                spawn: SpawnEnv {
                    ctx,
                    layout: Layout::from_settings(self.home.path(), &ctx.root),
                    briefs_dir: Layout::from_settings(self.home.path(), &ctx.root).briefs_dir(),
                    prompts_dir: shprd_core::prompts::prompts_dir(
                        &self.home.path().join(".config"),
                    ),
                    home: self.home.path().to_path_buf(),
                    settings: shprd_core::settings::Loaded::default(),
                    run: "t1".to_string(),
                    base_branch: "integration/m4".to_string(),
                    repo_name: self.repo_name(),
                    programs,
                    workers: vec!["sh".to_string()],
                    skills: Skills::default(),
                    gates: Vec::new(),
                    catalogs: std::collections::BTreeMap::new(),
                    data_dir: shprd_agents::data::DataDir::resolve(Some(self.home.path()), None),
                    compat: Vec::new(),
                    base_env,
                    // No wait: a fake pane that never reports an agent would
                    // otherwise stall every test.
                    ready_wait: Duration::ZERO,
                    transcript_roots,
                },
                reviews_dir: Layout::from_settings(self.home.path(), &ctx.root).reviews_root(),
                reviewer: reviewer_role(reviewer),
                // No wait before the retry either, so the two delivery tests run
                // through the same path without sleeping.
                brief_retry_wait: Duration::ZERO,
            }
        }

        /// A fake host that already has this repository's coordinator space.
        ///
        /// The reviewer is headless (no tab, no space of its own), so the fixture
        /// only seeds what a person would have opened.
        fn mux(&self) -> FakeMux {
            self.with_workspace(FakeMux::default().with_ready_agent())
        }

        /// A fake host with this repository's workspace that never detects an
        /// agent, so a brief typed into it cannot arrive until the test
        /// scripts the pane as ready.
        fn unready_mux(&self) -> FakeMux {
            self.with_workspace(FakeMux::default())
        }

        /// Records this repository's workspace in `mux`, as a launcher would.
        fn with_workspace(&self, mux: FakeMux) -> FakeMux {
            mux.create_space(&spawn::repo_space_name(&self.repo_name()), self.root())
                .unwrap_or_else(|err| panic!("{err}"));
            mux
        }
    }

    /// The pane id a review's reviewer tab gets as its root pane.
    ///
    /// Fake host ids are deterministic and the tests' workspace already exists,
    /// so the first tab a review creates is the reviewer's and its root pane is
    /// `pane-1`. Tests script state for this pane, and then assert the brief
    /// landed in it, so a wrong guess fails loudly rather than silently.
    fn reviewer_pane() -> PaneId {
        PaneId::new("pane-1")
    }

    /// Every `Escalated` event in the run log, as (task, body, default action).
    fn escalations(ctx: &Ctx) -> Vec<(Option<String>, String, String)> {
        let (_, events) = ctx.load_owned().unwrap_or_else(|err| panic!("{err}"));
        events
            .iter()
            .cloned()
            .filter_map(|event| match event.kind {
                EventKind::Escalated {
                    task,
                    body,
                    default_action,
                } => Some((task, body, default_action)),
                _ => None,
            })
            .collect()
    }

    /// The text of every prompt submitted to any pane, oldest first.
    fn prompts(mux: &FakeMux) -> Vec<String> {
        mux.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Write(_, text, _) => Some(text),
                _ => None,
            })
            .collect()
    }

    /// How often the host was asked whether the reviewer's pane is an agent,
    /// which is one question per brief delivery attempt.
    fn detection_polls(mux: &FakeMux) -> usize {
        mux.calls()
            .into_iter()
            .filter(|call| matches!(call, Call::AgentState(_)))
            .count()
    }

    /// A review request for `T1`.
    fn request(degraded: bool) -> ReviewRequest {
        ReviewRequest {
            task: "T1".to_string(),
            degraded,
            again: false,
            recovery: None,
        }
    }

    #[test]
    fn the_packet_carries_the_real_diff_and_the_contract() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.mux();

        let report = review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        assert_eq!(report.task, "T1");
        assert_eq!(report.attempt, 1);
        assert_eq!(report.agent, "codex");
        assert_eq!(report.model.as_deref(), Some("m1"));
        assert!(!report.degraded);
        assert_eq!(report.dir, packet_dir(&env.reviews_dir, "t1", "T1", 1));
        assert_eq!(
            report.brief,
            brief_path(&env.spawn.briefs_dir, "t1", "T1", 1)
        );

        // The diff is the task branch's own change, taken from its merge base.
        let diff = std::fs::read_to_string(report.dir.join("diff.patch"))
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(diff.starts_with("diff --git"), "{diff}");
        assert!(diff.contains("+and the change"), "{diff}");

        let contract = std::fs::read_to_string(report.dir.join("contract.md"))
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(contract.contains("Make review real"), "{contract}");
        assert!(contract.contains("the diff is reviewed"), "{contract}");
        assert!(contract.contains("README.md"), "{contract}");
        assert!(contract.contains("made it real"), "{contract}");

        let schema: Value = serde_json::from_str(
            &std::fs::read_to_string(report.dir.join("findings.schema.json"))
                .unwrap_or_else(|err| panic!("{err}")),
        )
        .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            schema["oneOf"][0]["items"]["properties"]["severity"]["enum"][0],
            "critical"
        );
        // The fields the reviewer prompt asks for are in the shipped schema.
        let props = &schema["oneOf"][0]["items"]["properties"];
        assert_eq!(props["pre_existing"]["type"], "boolean");
        assert_eq!(props["proof"]["type"], "string");
        assert_eq!(
            schema["oneOf"][1]["properties"]["findings"]["items"]["properties"]["proof"]["type"],
            "string"
        );
        // A reviewer may also write `{findings, decisions}`.
        assert_eq!(
            schema["oneOf"][1]["properties"]["decisions"]["items"]["required"][0],
            "title"
        );

        let brief = std::fs::read_to_string(&report.brief).unwrap_or_else(|err| panic!("{err}"));
        // The reviewer's own words lead the brief: the shipped reviewer prompt
        // is installed on first use and read in.
        assert!(
            brief.starts_with("You are a shprd reviewer") && !brief.contains("<!--"),
            "{brief}"
        );
        assert!(
            brief.contains("You review one finished attempt's work"),
            "{brief}"
        );
        // The reviewer writes and stops: no shprd verb is asked of it, because
        // its folder is outside the repository and the engine records the
        // verdict.
        assert!(!brief.contains("shprd agent"), "{brief}");
        assert!(
            brief.contains("Write `findings.json` in this folder once"),
            "{brief}"
        );
        assert!(brief.contains("# REVIEW "), "{brief}");
        assert!(!brief.contains(DEGRADED_LABEL), "{brief}");

        // The reviewer gets a disposable copy of the code at the reviewed head:
        // it may change it, and discarding it leaves the repository as it was.
        let copy = report.dir.join(COPY_DIR);
        assert!(copy.join("README.md").is_file(), "the copy holds the code");
        assert!(brief.contains("`worktree/` — a disposable copy"), "{brief}");
        std::fs::write(copy.join("README.md"), "the reviewer scribbled").unwrap_or_default();
        std::fs::write(copy.join("scratch.txt"), "x").unwrap_or_default();
        discard_copy(&ctx.root, &report.dir);
        assert!(!copy.exists(), "the copy is thrown away");
        let listed = Git::new(&ctx.root)
            .run(&["worktree", "list"])
            .unwrap_or_default();
        assert!(!listed.contains(COPY_DIR), "{listed}");
        let branch_readme = Git::new(&ctx.root)
            .run(&["show", "feature/t1:README.md"])
            .unwrap_or_default();
        assert!(
            !branch_readme.contains("scribbled"),
            "the branch is untouched"
        );
        discard_copy(&ctx.root, &report.dir); // nothing left is fine
    }

    #[test]
    fn a_later_round_checks_only_the_earlier_findings() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let mut task = spawn::task_of(&ctx.state().unwrap_or_else(|e| panic!("{e}")), "T1")
            .unwrap_or_else(|e| panic!("{e}"))
            .clone();
        let contract = |task: &Task| {
            render_contract(&ContractInput {
                task,
                asks: &[],
                proof_copies: &[],
                withheld_images: &[],
                protected: &[],
                delta_since: None,
                diff_base: None,
            })
        };
        assert!(
            !contract(&task).contains("later round"),
            "round 1 is a full review"
        );
        let brief_for = |task: &Task| {
            render_review_brief(&ReviewBrief {
                task,
                run: "r",
                attempt: 2,
                agent: "codex",
                model: None,
                dir: "/p",
                degraded: false,
                images_withheld: false,
                prompt: None,
                copy: false,
            })
        };
        assert!(!brief_for(&task).contains("Later round"));
        let attempt = task
            .attempts
            .last_mut()
            .unwrap_or_else(|| panic!("attempt"));
        attempt.gates.push(shprd_core::state::GateResult {
            gate: REVIEW_GATE.to_string(),
            passed: false,
            findings: vec![shprd_core::event::Finding {
                severity: shprd_core::event::Severity::Major,
                title: "the retry loop never stops".to_string(),
                location: Some("a.rs:1".to_string()),
                detail: "add a cap".to_string(),
            }],
            source: None,
            seq: 9,
        });
        let later = contract(&task);
        assert!(later.contains("later round: check only these"), "{later}");
        assert!(later.contains("the retry loop never stops"), "{later}");
        let brief = brief_for(&task);
        assert!(brief.contains("Later round: check only these"), "{brief}");
        assert!(
            brief.contains("only when it is `critical` and carries proof"),
            "{brief}"
        );
        assert!(brief.contains("\"pre_existing\": true"), "{brief}");
    }

    /// The contract for a task with one completed attempt, as text.
    ///
    /// It goes through the real log: the asks are folded events, so a test that
    /// built them by hand would not prove the packet reads what the run
    /// recorded.
    fn contract_text(scratch: &Scratch, answers: &[(&str, Option<&str>)]) -> String {
        let ctx = scratch.ctx();
        ctx.commit(EventKind::Spawned {
            task: "T1".to_string(),
            attempt: 1,
            agent: "sh".to_string(),
            model: None,
            worktree: "/tmp/wt/T1".to_string(),
            branch: "feature/t1".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        for (n, (ask, answer)) in answers.iter().enumerate() {
            ctx.commit(EventKind::AskRaised {
                task: "T1".to_string(),
                ask: (*ask).to_string(),
                ask_kind: shprd_core::ask::AskKind::Question,
                text: format!("question {n}"),
                options: vec!["add".to_string(), "sum".to_string()],
                created_at_ms: 1_000,
                expires_at_ms: None,
            })
            .unwrap_or_else(|err| panic!("{err}"));
            if let Some(answer) = answer {
                ctx.commit(EventKind::AskAnswered {
                    task: "T1".to_string(),
                    ask: (*ask).to_string(),
                    answer: (*answer).to_string(),
                })
                .unwrap_or_else(|err| panic!("{err}"));
            }
        }
        ctx.commit(EventKind::Reported {
            task: "T1".to_string(),
            attempt: 1,
            status: ReportStatus::Completed,
            summary: "made it real".to_string(),
            tests: vec!["cargo test".to_string()],
            checks: vec![shprd_core::event::CheckReport::passed(
                "tests",
                "cargo test",
            )],
            changed_paths: vec!["README.md".to_string()],
            commit: None,
            skills_used: Vec::new(),
            proofs: vec![".shprd/proof/test-run.txt".to_string()],
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        let task = spawn::task_of(&state, "T1").unwrap_or_else(|err| panic!("{err}"));
        let asks: Vec<(TaskId, AskId, AskRecord)> = state
            .asks
            .iter()
            .map(|((task, ask), record)| (task.clone(), ask.clone(), record.clone()))
            .collect();
        render_contract(&ContractInput {
            task,
            asks: &asks,
            proof_copies: &[],
            withheld_images: &[],
            protected: &[],
            delta_since: None,
            diff_base: None,
        })
    }

    #[test]
    fn a_redo_of_a_decided_attempt_is_reviewed_on_its_delta_alone() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        let task = &state.tasks["T1"];
        let render = |delta_since| {
            render_contract(&ContractInput {
                task,
                asks: &[],
                proof_copies: &[],
                withheld_images: &[],
                protected: &[],
                delta_since,
                diff_base: None,
            })
        };
        let delta = render(Some("abc1234"));
        assert!(
            delta.contains("Only the change since the person's decision is under review")
                && delta.contains("abc1234")
                && delta.contains("do not review the earlier work again"),
            "{delta}"
        );
        assert!(
            !render(None).contains("under review"),
            "an ordinary review has no such section"
        );
    }

    #[test]
    fn a_contract_for_work_outside_the_declared_paths_calls_them_a_hint() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        let mut task = (*state.tasks["T1"]).clone();
        // The attempt changed README.md; the task declared only docs.
        task.scope = vec!["docs".to_string()];
        let contract = render_contract(&ContractInput {
            task: &task,
            asks: &[],
            proof_copies: &[],
            withheld_images: &[],
            protected: &[],
            delta_since: None,
            diff_base: None,
        });
        assert!(
            contract.contains("## Where the task was expected to work (a hint, not a limit)"),
            "{contract}"
        );
        assert!(contract.contains("README.md"), "{contract}");
        for word in [
            "outside scope",
            "outside the scope",
            "only paths",
            "Also allowed",
        ] {
            assert!(!contract.contains(word), "{word:?} in {contract}");
        }
        assert!(!contract.contains("Touches protected paths"), "{contract}");
        let flagged = render_contract(&ContractInput {
            task: &task,
            asks: &[],
            proof_copies: &[],
            withheld_images: &[],
            protected: &["AGENTS.md".to_string()],
            delta_since: None,
            diff_base: None,
        });
        assert!(
            flagged.contains("Touches protected paths: AGENTS.md. The task did not name them"),
            "{flagged}"
        );
    }

    #[test]
    fn the_contract_carries_the_attempts_asks_and_their_answers() {
        let scratch = Scratch::new();
        let contract = contract_text(&scratch, &[("c1", Some("add"))]);
        let snapshot = "\n\
## Asks raised during this attempt

- question `c1`: question 0
  - options: add, sum
  - answer: add

## What the agent reported
";
        let start = contract
            .find("\n## Asks raised during this attempt")
            .unwrap_or_else(|| panic!("the packet carries the asks: {contract}"));
        assert!(
            contract[start..].starts_with(snapshot),
            "the ask section is the answered card: {contract}"
        );
        assert!(
            contract.contains("- proof:\n  - .shprd/proof/test-run.txt\n"),
            "the proof is in the packet: {contract}"
        );
    }

    /// An ask record the way the fold holds it.
    fn ask_record(id: &str, seq: u64, answer: Option<&str>) -> AskRecord {
        AskRecord {
            id: id.to_string(),
            task: "T1".to_string(),
            kind: shprd_core::ask::AskKind::Question,
            text: format!("text of {id}"),
            options: vec!["yes".to_string()],
            created_at_ms: 1_000,
            expires_at_ms: None,
            raised_seq: seq,
            answer: answer.map(|text| shprd_core::state::AskAnswerRecord {
                text: text.to_string(),
                seq: seq + 1,
            }),
        }
    }

    #[test]
    fn a_later_attempts_contract_carries_asks_answered_in_an_earlier_one() {
        let attempt = Attempt {
            n: 2,
            agent: "claude".to_string(),
            model: None,
            worktree: "/wt".to_string(),
            branch: "b".to_string(),
            report: None,
            gates: Vec::new(),
            reviews: Vec::new(),
            spawn_seq: Some(50),
            stopped: false,
            reopened: false,
            clash_fix: None,
        };
        let asks: Vec<(TaskId, AskId, AskRecord)> = vec![
            ("dictation", Some("use mic")),
            ("scope-widen-1", Some("keep")),
            ("hand-in-refused-2-1", None),
        ]
        .into_iter()
        .zip([10u64, 60, 70])
        .map(|((id, answer), seq)| {
            (
                "T1".to_string(),
                id.to_string(),
                ask_record(id, seq, answer),
            )
        })
        .collect();
        let mut asks = asks;
        asks.push((
            "T2".to_string(),
            "foreign".to_string(),
            ask_record("foreign", 11, Some("no")),
        ));
        asks.push((
            "T1".to_string(),
            "never-answered".to_string(),
            ask_record("never-answered", 12, None),
        ));
        let text = asks_section("T1", Some(&attempt), &asks);
        let earlier = text
            .find("## Asks raised in earlier attempts")
            .unwrap_or_else(|| panic!("an earlier group: {text}"));
        let cards = text
            .find("## Cards the engine raised")
            .unwrap_or_else(|| panic!("a cards group: {text}"));
        assert!(
            text.contains("- none: this attempt asked the person nothing"),
            "{text}"
        );
        let earlier_part = &text[earlier..cards];
        assert!(
            earlier_part.contains("`dictation`") && earlier_part.contains("answer: use mic"),
            "{text}"
        );
        let cards_part = &text[cards..];
        assert!(
            cards_part.contains("`scope-widen-1`") && cards_part.contains("`hand-in-refused-2-1`"),
            "{text}"
        );
        assert!(!earlier_part.contains("scope-widen"), "{text}");
        assert!(!text.contains("foreign"), "{text}");
        assert!(!text.contains("never-answered"), "{text}");
    }

    #[test]
    fn the_contract_says_plainly_when_an_ask_is_unanswered() {
        let scratch = Scratch::new();
        let contract = contract_text(&scratch, &[("c1", None)]);
        assert!(
            contract.contains(
                "- question `c1`: question 0\n  - options: add, sum\n  - answer: unanswered\n"
            ),
            "{contract}"
        );
    }

    #[test]
    fn the_contract_says_so_when_the_attempt_asked_nothing() {
        let scratch = Scratch::new();
        let contract = contract_text(&scratch, &[]);
        assert!(
            contract.contains(
                "## Asks raised during this attempt\n\n- none: this attempt asked the person nothing\n"
            ),
            "{contract}"
        );
    }

    /// The packet on disk, not just the renderer: `write_packet` reads the fold,
    /// so a card raised and answered between the attempt's spawn and its report
    /// reaches the reviewer.
    #[test]
    fn the_written_packet_carries_the_attempts_own_ask() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        ctx.commit(EventKind::Spawned {
            task: "T1".to_string(),
            attempt: 1,
            agent: "sh".to_string(),
            model: None,
            worktree: "/tmp/wt/T1".to_string(),
            branch: "feature/t1".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let raised = ctx
            .commit(EventKind::AskRaised {
                task: "T1".to_string(),
                ask: "c1".to_string(),
                ask_kind: shprd_core::ask::AskKind::Question,
                text: "which name?".to_string(),
                options: vec!["add".to_string(), "sum".to_string()],
                created_at_ms: 1_000,
                expires_at_ms: None,
            })
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(raised.seq > 0, "the ask is in the log");
        ctx.commit(EventKind::Reported {
            task: "T1".to_string(),
            attempt: 1,
            status: ReportStatus::Completed,
            summary: "made it real".to_string(),
            tests: vec!["cargo test".to_string()],
            checks: vec![shprd_core::event::CheckReport::passed(
                "tests",
                "cargo test",
            )],
            changed_paths: vec!["README.md".to_string()],
            commit: None,
            skills_used: Vec::new(),
            proofs: Vec::new(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let env = scratch.review_env(&ctx, Some("codex/m1"));

        let report =
            review(&scratch.mux(), &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));
        let contract = std::fs::read_to_string(report.dir.join("contract.md"))
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(
            contract.contains(
                "## Asks raised during this attempt\n\n- question `c1`: which name?\n  - options: add, sum\n  - answer: unanswered\n"
            ),
            "the packet on disk carries the ask: {contract}"
        );
    }

    #[test]
    fn a_reviewer_from_the_authors_vendor_is_refused() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        // `pi` and `sh` are both single-vendor here and both read as `pi`, so
        // neither can review the other's work: the rule is about the model's
        // family, not the program.
        let env = scratch.review_env(&ctx, Some("pi/m1"));
        let mux = scratch.mux();

        let err = review(&mux, &env, &request(false)).unwrap_err();

        assert_eq!(err.exit_code(), 2);
        let message = format!("{err}");
        assert!(
            message.contains("both run models from the pi family"),
            "{message}"
        );
        assert!(message.contains("--degraded"), "{message}");
        // Nothing was written and no tab was opened.
        assert!(!env.reviews_dir.exists(), "no packet may be written");
        assert!(
            mux.calls()
                .iter()
                .all(|call| !matches!(call, Call::Spawn(..))),
            "no tab may be opened"
        );
    }

    /// The packet's delta for a clash redo reads the run's integration branch,
    /// the base the service judged it on, not the run's base branch.
    /// A clash redo's packet; `passed` is a review that passed before the clash,
    /// else a failed one a person took as it is.
    fn clash_redo_packet(passed: bool) {
        clash_packet(passed, false);
    }

    /// A clash's packet: `same_session` is the clash handed back to the
    /// attempt's own worker (one attempt, the resolution handed in again),
    /// else a redo as attempt 2.
    fn clash_packet(passed: bool, same_session: bool) {
        let scratch = Scratch::new();
        let root = scratch.root();
        // Work lands on the integration branch that clashes with the task.
        git(root, &["checkout", "-q", "integration/m4"]);
        std::fs::write(root.join("README.md"), "scratch\ntheirs\n").unwrap();
        git(root, &["commit", "-q", "-a", "-m", "integration moves"]);
        let accepted = {
            git(root, &["checkout", "-q", "feature/t1"]);
            let out = Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(root)
                .output()
                .unwrap_or_else(|err| panic!("{err}"));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        // The redo merges the integration branch and writes the resolution.
        let merged = Command::new("git")
            .args(["merge", "--no-edit", "integration/m4"])
            .current_dir(root)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(!merged.status.success(), "the merge must clash");
        std::fs::write(root.join("README.md"), "scratch\nresolved\n").unwrap();
        git(root, &["commit", "-q", "-a", "-m", "resolve the clash"]);
        git(root, &["checkout", "-q", "main"]);

        let human = scratch.ctx();
        let engine = Ctx::new(root.to_path_buf(), Actor::Engine, false, true);
        let spawned = |attempt| EventKind::Spawned {
            task: "T1".to_string(),
            attempt,
            agent: "sh".to_string(),
            model: None,
            worktree: "/tmp/wt/T1".to_string(),
            branch: "feature/t1".to_string(),
        };
        let reported = |attempt, commit: Option<String>| EventKind::Reported {
            task: "T1".to_string(),
            attempt,
            status: ReportStatus::Completed,
            summary: "made it real".to_string(),
            tests: vec!["cargo test".to_string()],
            checks: vec![shprd_core::event::CheckReport::passed(
                "tests",
                "cargo test",
            )],
            changed_paths: vec!["README.md".to_string()],
            commit,
            skills_used: Vec::new(),
            proofs: Vec::new(),
        };
        let commit = |ctx: &Ctx, kind| {
            ctx.commit(kind).unwrap_or_else(|err| panic!("{err}"));
        };
        commit(&engine, spawned(1));
        commit(&engine, reported(1, Some(accepted.clone())));
        commit(
            &engine,
            EventKind::ReviewRequested {
                task: "T1".to_string(),
                attempt: 1,
                reviewer: "codex".to_string(),
                degraded: false,
                note: None,
                head: Some(accepted.clone()),
            },
        );
        let source = Some(shprd_core::event::ReviewSource {
            reviewer: "codex".to_string(),
            findings_sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                .to_string(),
            request_seq: 5,
        });
        if passed {
            commit(
                &engine,
                EventKind::GatePassed {
                    task: "T1".to_string(),
                    attempt: 1,
                    gate: "review".to_string(),
                    findings: Vec::new(),
                    source,
                },
            );
        } else {
            commit(
                &engine,
                EventKind::GateFailed {
                    task: "T1".to_string(),
                    attempt: 1,
                    gate: "review".to_string(),
                    findings: vec![shprd_core::event::Finding {
                        severity: shprd_core::event::Severity::Major,
                        title: "a finding".to_string(),
                        location: None,
                        detail: String::new(),
                    }],
                    source: Some(shprd_core::event::ReviewSource {
                        reviewer: "codex".to_string(),
                        findings_sha256:
                            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                                .to_string(),
                        request_seq: 5,
                    }),
                },
            );
            commit(
                &human,
                EventKind::Override {
                    task: "T1".to_string(),
                    rule: shprd_core::rules::INTEGRATE_AFTER_FAILED_GATE.to_string(),
                    reason: "take it as it is".to_string(),
                    attempt: None,
                    gate: None,
                },
            );
        }
        commit(
            &engine,
            EventKind::GateFailed {
                task: "T1".to_string(),
                attempt: 1,
                gate: shprd_core::rules::LANDING_CONFLICT_GATE.to_string(),
                findings: Vec::new(),
                source: None,
            },
        );
        if same_session {
            commit(
                &engine,
                EventKind::ClashFixSent {
                    task: "T1".to_string(),
                    attempt: 1,
                    files: vec!["README.md".to_string()],
                    how: "typed into its open session".to_string(),
                },
            );
            commit(&engine, reported(1, None));
        } else {
            commit(&engine, spawned(2));
            commit(&engine, reported(2, None));
        }

        let mut env = scratch.review_env(&human, Some("codex/m1"));
        // The run's base differs from its integration branch.
        env.spawn.base_branch = "main".to_string();
        let report =
            review(&scratch.mux(), &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));
        let patch = std::fs::read_to_string(report.dir.join("diff.patch"))
            .unwrap_or_else(|err| panic!("{err}"));
        // Against the integration branch the delta is the resolution of the
        // clash; against the run's base it would be the integration's own work.
        assert!(
            patch.contains("resolved") && patch.contains("<<<<<<<"),
            "the packet holds the resolution delta: {patch}"
        );
        let contract = std::fs::read_to_string(report.dir.join("contract.md"))
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(contract.contains("Only the change since"), "{contract}");
    }

    #[test]
    fn a_clash_redo_packet_holds_the_delta_against_the_integration_branch() {
        clash_redo_packet(false);
    }

    #[test]
    fn a_clash_redo_of_a_reviewed_attempt_packet_holds_only_the_resolution() {
        clash_redo_packet(true);
    }

    #[test]
    fn a_clash_fixed_in_the_workers_own_session_is_reviewed_on_the_resolution_alone() {
        clash_packet(true, true);
    }

    #[test]
    fn a_hand_in_that_clashes_is_sent_back_before_a_reviewer_starts() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        // Work landed on the integration branch after the task was cut, in the
        // very file the task edited.
        let root = scratch.root();
        git(root, &["checkout", "-q", "integration/m4"]);
        std::fs::write(root.join("README.md"), "scratch\nsomeone else's change\n").unwrap();
        git(root, &["commit", "-q", "-a", "-m", "landed meanwhile"]);
        git(root, &["checkout", "-q", "main"]);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.mux();

        let err = review(&mux, &env, &request(false)).unwrap_err();

        let message = format!("{err}");
        assert!(message.contains("No review was started"), "{message}");
        assert!(message.contains("README.md"), "{message}");
        // No review was asked for: no packet, no request, no tab.
        assert!(!env.reviews_dir.exists(), "no packet may be written");
        assert!(
            mux.calls()
                .iter()
                .all(|call| !matches!(call, Call::Spawn(..))),
            "no reviewer tab may be opened"
        );
        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        let task = &state.tasks["T1"];
        assert!(task.attempts[0].reviews.is_empty(), "no review round spent");
        assert!(
            shprd_core::rules::landing_conflict(task),
            "the clash is recorded as the landing's failed gate so the redo is planned"
        );
    }

    /// The programs a family-aware review sees: pi and opencode run other
    /// vendors' models, kilo is a free router, claude and codex are
    /// single-vendor.
    fn family_programs() -> Vec<Program> {
        vec![
            Program {
                spec: fake_model_spec("pi", "pi", true, true),
                installed: true,
            },
            Program {
                spec: fake_model_spec("kilo", "kilo", true, false),
                installed: true,
            },
            Program {
                spec: fake_spec("opencode", "opencode"),
                installed: true,
            },
            Program {
                spec: fake_spec("claude", "anthropic"),
                installed: true,
            },
            Program {
                spec: fake_spec("codex", "openai"),
                installed: true,
            },
        ]
    }

    #[test]
    fn a_pi_worker_on_deepseek_is_reviewed_by_a_pi_reviewer_on_claude() {
        // Same CLI, two model families: this is cross-vendor review, and must
        // not be refused just because `pi` wrote it and `pi` reviews it.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported_with(&ctx, "pi", Some("deepseek/deepseek-v4.1-flash"));
        let env =
            scratch.review_env_with(&ctx, Some("pi/claude/claude-opus-5-5"), family_programs());
        let mux = scratch.mux();

        let report = review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        assert!(!report.degraded, "the review is cross-vendor");
        assert_eq!(report.agent, "pi");
        assert!(report.dir.is_dir(), "the packet was written");
    }

    #[test]
    fn a_claude_to_pi_handoff_leaves_a_cross_vendor_review_unblocked() {
        // The attempt started on claude/sonnet and was handed to pi on
        // deepseek: the attempt's model is pi's, so the vendor check reads the
        // agent now writing, not `pi/sonnet`, which names no family.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported_with(&ctx, "claude", Some("sonnet"));
        // A handoff of a handed-in task reopens it first, as the verb does.
        ctx.commit(EventKind::TaskReopened {
            task: "T1".to_string(),
            attempt: 1,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::HandedOff {
            task: "T1".to_string(),
            from_agent: "claude".to_string(),
            to_agent: "pi".to_string(),
            checkpoint: "abc".to_string(),
            reason: Some("test".to_string()),
            to_model: Some("deepseek/deepseek-v4.1-flash".to_string()),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::Reported {
            task: "T1".to_string(),
            attempt: 1,
            status: ReportStatus::Completed,
            summary: "pi finished it".to_string(),
            tests: vec!["cargo test".to_string()],
            checks: vec![shprd_core::event::CheckReport::passed(
                "tests",
                "cargo test",
            )],
            changed_paths: vec!["README.md".to_string()],
            commit: None,
            skills_used: Vec::new(),
            proofs: Vec::new(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let env = scratch.review_env_with(&ctx, Some("codex/gpt-5-codex"), family_programs());
        let mux = scratch.mux();

        let report = review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        assert!(!report.degraded, "the review is cross-vendor");
        assert!(report.dir.is_dir(), "the packet was written");
    }

    #[test]
    fn a_pi_worker_on_claude_cannot_be_reviewed_by_claude_code() {
        // Two CLIs, one model family: this is not cross-vendor review, so it is
        // refused rather than passed.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported_with(&ctx, "pi", Some("claude/claude-opus-5-5"));
        let env = scratch.review_env_with(&ctx, Some("claude/claude-opus-5-5"), family_programs());
        let mux = scratch.mux();

        let err = review(&mux, &env, &request(false)).unwrap_err();

        assert_eq!(err.exit_code(), 2);
        let message = format!("{err}");
        assert!(
            message.contains("both run models from the anthropic family"),
            "{message}"
        );
        assert!(message.contains("--degraded"), "{message}");
        assert!(!env.reviews_dir.exists(), "no packet may be written");
    }

    #[test]
    fn turning_cross_vendor_off_lets_a_same_vendor_review_run_unlabelled() {
        // The same pair `a_pi_worker_on_claude_cannot_be_reviewed_by_claude_code`
        // refuses: with `review.cross_vendor = false` it runs, and is not labelled.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported_with(&ctx, "pi", Some("claude/claude-opus-5-5"));
        let mut env =
            scratch.review_env_with(&ctx, Some("claude/claude-opus-5-5"), family_programs());
        env.reviewer.same_vendor_ok = true;
        let mux = scratch.mux();

        let report = review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        assert!(!report.degraded, "nothing is labelled when the rule is off");
        assert!(report.dir.is_dir(), "the packet was written");
    }

    #[test]
    fn the_cross_vendor_setting_reaches_the_review_environment() {
        // `ReviewEnv::build` reads the switch from the settings, so the verb that
        // runs the review honours it without a restart.
        let home = tempfile::tempdir().unwrap_or_else(|err| panic!("{err}"));
        let repo = tempfile::tempdir().unwrap_or_else(|err| panic!("{err}"));
        let write = |text: &str| {
            let dir = home.path().join(".config").join("shprd");
            std::fs::create_dir_all(&dir).unwrap_or_else(|err| panic!("{err}"));
            std::fs::write(dir.join("settings.toml"), text).unwrap_or_else(|err| panic!("{err}"));
        };
        let ctx = Ctx::new(repo.path().to_path_buf(), Actor::Human, false, true);
        ctx.commit(EventKind::RunStarted {
            run_id: "t1".to_string(),
            repo: "r".to_string(),
            base_branch: "main".to_string(),
            integration_branch: "main".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        write("version = 1\n");
        let on = ReviewEnv::build(&ctx, Some(home.path())).unwrap_or_else(|err| panic!("{err}"));
        assert!(!on.reviewer.same_vendor_ok);
        write("version = 1\n[review]\ncross_vendor = false\n");
        let off = ReviewEnv::build(&ctx, Some(home.path())).unwrap_or_else(|err| panic!("{err}"));
        assert!(off.reviewer.same_vendor_ok);
    }

    #[test]
    fn a_review_the_service_starts_reuses_the_resolved_host() {
        let home = tempfile::tempdir().unwrap_or_else(|err| panic!("{err}"));
        let repo = tempfile::tempdir().unwrap_or_else(|err| panic!("{err}"));
        let ctx = Ctx::new(repo.path().to_path_buf(), Actor::Human, false, true);
        let probe = crate::host::Probe {
            core: Some("0.1.22".to_string()),
            window: true,
            ..Default::default()
        };
        let counts = crate::host::test_select::install(probe);
        // The service resolved at start.
        let _ = crate::host::select();
        // Starting a review (the task does not exist, so it fails after the host
        // is picked) and starting one again must not probe the machine again.
        let _ = start_review(&ctx, home.path(), "no-such-task", false);
        let _ = start_review(&ctx, home.path(), "no-such-task", true);
        crate::host::test_select::uninstall();
        assert_eq!(counts.resolves.get(), 1, "one probe for the whole service");
        assert_eq!(counts.opens.get(), 3, "each review still opens the host");
    }

    #[test]
    fn a_worker_on_a_router_is_never_assumed_independent() {
        // `kilo/kilo-auto/free` names no model family, so nothing proves the
        // reviewer differs. A wrong-but-passing review is worse than a
        // degraded one, so the review is refused unless it may be labelled.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported_with(&ctx, "kilo", Some("kilo-auto/free"));
        let env = scratch.review_env_with(&ctx, Some("codex/gpt-5-codex"), family_programs());
        let mux = scratch.mux();

        let err = review(&mux, &env, &request(false)).unwrap_err();

        assert_eq!(err.exit_code(), 2);
        let message = format!("{err}");
        assert!(
            message.contains(
                "cannot prove the reviewer is a different vendor: kilo/kilo-auto/free \
                 has no known model family"
            ),
            "{message}"
        );

        let degraded = review(&mux, &env, &request(true)).unwrap_or_else(|err| panic!("{err}"));
        assert!(degraded.degraded, "a labelled review is allowed");
    }

    #[test]
    fn a_degraded_review_is_allowed_and_says_so() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("pi/m1"));
        let mux = scratch.mux();

        let report = review(&mux, &env, &request(true)).unwrap_or_else(|err| panic!("{err}"));

        assert!(report.degraded);
        let brief = std::fs::read_to_string(&report.brief).unwrap_or_else(|err| panic!("{err}"));
        assert!(brief.contains(DEGRADED_LABEL), "{brief}");
        assert!(report.dir.is_dir(), "the packet was written anyway");
        // The tab record names the tab the review opened, beside the brief.
        let recorded = tab_record_path(&env.spawn.briefs_dir, "t1", "T1", 1);
        let tab_id = std::fs::read_to_string(&recorded).unwrap_or_else(|err| panic!("{err}"));
        assert!(!tab_id.trim().is_empty(), "the record names no tab");
        assert!(
            mux.calls().iter().any(|call| matches!(
                call,
                Call::Spawn(_, title, _, _, _) if title == &report.tab
            )),
            "no tab titled {:?} was opened",
            report.tab
        );
    }

    #[test]
    fn the_reviewer_starts_in_the_real_path_of_a_symlinked_packet() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let mut env = scratch.review_env(&ctx, Some("codex/m1"));
        let real = scratch.home.path().join("real-reviews");
        std::fs::create_dir_all(&real).unwrap();
        let link = scratch.home.path().join("link-reviews");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        env.reviews_dir = link;
        let mux = scratch.mux();

        let report = review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        let cwd = mux
            .calls()
            .iter()
            .find_map(|call| match call {
                Call::Spawn(_, title, _, _, cwd) if title == &report.tab => Some(cwd.clone()),
                _ => None,
            })
            .expect("the reviewer was spawned");
        assert_eq!(cwd, report.dir.canonicalize().unwrap());
        assert!(cwd.starts_with(real.canonicalize().unwrap()), "{cwd:?}");
    }

    #[test]
    fn the_reviewer_tab_starts_in_the_packet_not_the_worktree() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.mux();

        let report = review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        let calls = mux.calls();
        let (title, cwd) = calls
            .iter()
            .find_map(|call| match call {
                Call::Spawn(_, title, _, _, cwd) => Some((title.clone(), cwd.clone())),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no tab was created: {calls:?}"));
        assert_eq!(
            cwd,
            real_dir(&report.dir),
            "the tab must start in the packet"
        );
        assert_eq!(cwd, real_dir(&packet_dir(&env.reviews_dir, "t1", "T1", 1)));
        assert_eq!(
            cwd,
            real_dir(&env.spawn.layout.reviews_root())
                .join("t1")
                .join("T1-a1"),
            "the packet is keyed on the repository as well as the run"
        );
        assert_ne!(
            cwd,
            std::path::PathBuf::from("/tmp/wt/T1"),
            "the tab must never start in the worktree"
        );
        // A reviewer's title says so, so it never reads as the worker's.
        assert_eq!(title, reviewer_title("codex", "T1"));
        assert_ne!(title, spawn::worker_title("codex", "T1"), "{title}");

        let pairs = calls
            .iter()
            .find_map(|call| match call {
                Call::Spawn(_, _, _, pairs, _) => Some(pairs.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("the reviewer CLI was not started: {calls:?}"));
        assert!(
            pairs.contains(&("SHPRD_ACTOR".to_string(), Some("agent:codex".to_string()))),
            "{pairs:?}"
        );
        assert!(
            pairs.contains(&(
                "SHPRD_REPO".to_string(),
                Some(real_dir(&report.dir).display().to_string())
            )),
            "{pairs:?}"
        );
        // The agent's `shprd` is this service's own, first on its PATH.
        let exe = std::env::current_exe().unwrap_or_default();
        let exe = exe.canonicalize().unwrap_or(exe);
        assert!(
            pairs.contains(&("SHPRD_BIN".to_string(), Some(exe.display().to_string()))),
            "{pairs:?}"
        );
        let dir = exe
            .parent()
            .map(|dir| dir.display().to_string())
            .unwrap_or_default();
        assert!(
            pairs.iter().any(|(key, value)| key == "PATH"
                && value
                    .as_deref()
                    .is_some_and(|path| path.starts_with(&format!("{dir}:")) || path == dir)),
            "{pairs:?}"
        );
        // A reviewer may not push, so the remote credentials are dropped.
        assert!(pairs.contains(&("GH_TOKEN".to_string(), None)), "{pairs:?}");
        assert!(
            !pairs.contains(&("GH_TOKEN".to_string(), Some("secret".to_string()))),
            "{pairs:?}"
        );
        // The spec has no system-prompt arguments, so the brief is typed in.
        assert!(
            calls
                .iter()
                .any(|call| matches!(call, Call::Write(_, text, _) if text.contains("# REVIEW "))),
            "the brief was never typed in: {calls:?}"
        );
    }

    /// The argv the first reviewer tab's CLI was started with.
    fn launched_argv(mux: &FakeMux) -> Vec<String> {
        mux.calls()
            .into_iter()
            .find_map(|call| match call {
                Call::Spawn(_, _, argv, _, _) => Some(argv),
                _ => None,
            })
            .unwrap_or_else(|| panic!("the reviewer CLI was not started"))
    }

    #[test]
    fn the_reviewer_comes_from_the_settings_role() {
        // The program, model, effort and access mode are the reviewer role's
        // own, resolved through the settings, not a separate config value.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let mut env = scratch.review_env_with(
            &ctx,
            None,
            vec![
                Program {
                    spec: fake_spec("sh", "pi"),
                    installed: true,
                },
                Program {
                    // Its session record is readable, so its read-only mode can
                    // hand in a verdict.
                    spec: {
                        let mut spec = fake_spec("codex", "openai");
                        spec.transcript.format =
                            Some(shprd_agents::spec::TranscriptFormat::PiJsonl);
                        spec
                    },
                    installed: true,
                },
            ],
        );
        env.reviewer = settings_reviewer(
            "[roles.reviewer]\nagent = \"codex\"\nmodel = \"m1\"\neffort = \"high\"\nperm = \"read-only\"\n",
        );
        let reviewer = env
            .reviewer
            .agent
            .as_ref()
            .unwrap_or_else(|| panic!("no program"));
        assert_eq!(reviewer.value, "codex");
        assert_eq!(
            reviewer.source,
            LayerSource::You,
            "the reviewer comes from the person's settings"
        );
        let mux = scratch.mux();

        let report = review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        assert_eq!(report.agent, "codex");
        assert_eq!(report.model.as_deref(), Some("m1"));
        let argv = launched_argv(&mux);
        assert!(
            argv.windows(2)
                .any(|pair| pair == ["--model".to_string(), "m1".to_string()]),
            "the role's model reaches the CLI: {argv:?}"
        );
        assert!(
            argv.windows(2)
                .any(|pair| pair == ["--effort".to_string(), "high".to_string()]),
            "the role's effort reaches the CLI: {argv:?}"
        );
        assert!(
            argv.windows(2)
                .any(|pair| pair == ["--mode".to_string(), "read-only".to_string()]),
            "the role's read-only mode reaches the CLI: {argv:?}"
        );
    }

    #[test]
    fn the_legacy_roster_reviewer_still_resolves_and_says_where_it_came_from() {
        // A person who named the reviewer the pre-M9 way keeps it: the old
        // config file is the lower settings layer, and the role says so.
        let role = legacy_reviewer(
            "[roster]\nreviewer = \"codex/gpt-5-codex\"\n\n[roster.effort]\n\"codex/gpt-5-codex\" = \"high\"\n",
        );
        assert_eq!(role.agent(), Some("codex"));
        assert_eq!(role.model(), Some("gpt-5-codex"));
        assert_eq!(role.effort(), Some("high"));
        assert_eq!(
            role.agent.as_ref().map(|agent| agent.source),
            Some(LayerSource::Legacy),
            "the reviewer's program comes from the old config file"
        );
    }

    #[test]
    fn the_cross_vendor_check_uses_the_settings_reviewer() {
        // The same family on both sides is refused, and the message names the
        // programme the settings chose: the check reads the resolved role.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported_with(&ctx, "pi", Some("deepseek/deepseek-v4.1-flash"));
        let mut env = scratch.review_env_with(&ctx, None, family_programs());
        env.reviewer = settings_reviewer(
            "[roles.reviewer]\nagent = \"pi\"\nmodel = \"deepseek/deepseek-v4.1-flash\"\n",
        );
        let mux = scratch.mux();

        let err = review(&mux, &env, &request(false)).expect_err("the families match");
        assert_eq!(err.exit_code(), 2);
        let message = format!("{err}");
        assert!(
            message.contains("both run models from the deepseek family"),
            "{message}"
        );
        assert!(!env.reviews_dir.exists(), "a refused review writes nothing");
    }

    #[test]
    fn a_settings_role_that_may_not_review_is_refused() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let mut env = scratch.review_env(&ctx, None);
        env.reviewer = settings_reviewer(
            "[roles.reviewer]\nagent = \"codex\"\nmodel = \"m1\"\nkind = \"worker\"\nreadonly = false\n",
        );
        let mux = scratch.mux();

        let err = review(&mux, &env, &request(false)).expect_err("a worker role may not review");
        let message = format!("{err}");
        assert!(message.contains("may not review"), "{message}");
        assert!(message.contains("readonly"), "{message}");
        assert_eq!(opened_tabs(&mux).len(), 0, "no reviewer tab opened");
    }

    #[test]
    fn a_system_prompt_reviewer_is_given_the_kickoff() {
        // A CLI whose brief arrives as a system prompt starts idle: without the
        // kickoff turn it never reads the packet, and the review sits for ever.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env_with(
            &ctx,
            Some("codex/m1"),
            vec![
                Program {
                    spec: fake_spec("sh", "pi"),
                    installed: true,
                },
                Program {
                    spec: fake_prompt_spec("codex", "openai"),
                    installed: true,
                },
            ],
        );
        let mux = scratch.mux();

        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        let argv = launched_argv(&mux);
        assert!(
            argv.contains(&"--system-prompt".to_string()),
            "the brief travels as a system prompt: {argv:?}"
        );
        assert_eq!(
            prompts(&mux),
            vec![format!("[from shprd] {}", deliver::KICKOFF)],
            "the reviewer gets the same first turn a worker gets"
        );
        assert!(
            escalations(&ctx).is_empty(),
            "a delivered kickoff escalates nothing"
        );
    }

    #[test]
    fn a_kickoff_that_never_arrives_is_escalated() {
        // The reviewer's pane never becomes an agent, so the kickoff cannot be
        // typed in: the review must not sit silently idle.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env_with(
            &ctx,
            Some("codex/m1"),
            vec![
                Program {
                    spec: fake_spec("sh", "pi"),
                    installed: true,
                },
                Program {
                    spec: fake_prompt_spec("codex", "openai"),
                    installed: true,
                },
            ],
        );
        let mux = scratch.unready_mux();

        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        let escalations = escalations(&ctx);
        assert_eq!(escalations.len(), 1, "{escalations:?}");
        assert_eq!(
            escalations[0].1, "review kickoff not delivered",
            "the ledger says which turn was lost"
        );
        assert!(
            escalations[0]
                .2
                .contains("delivers the review kickoff again"),
            "the default action names the same turn: {:?}",
            escalations[0].2
        );
        assert!(prompts(&mux).is_empty(), "nothing may be typed in");
    }

    fn kickoff_env<'a>(scratch: &Scratch, ctx: &'a Ctx) -> ReviewEnv<'a> {
        scratch.review_env_with(
            ctx,
            Some("codex/m1"),
            vec![
                Program {
                    spec: fake_spec("sh", "pi"),
                    installed: true,
                },
                Program {
                    spec: fake_prompt_spec("codex", "openai"),
                    installed: true,
                },
            ],
        )
    }

    #[test]
    fn a_reviewer_that_is_already_working_raises_no_kickoff_card() {
        // Detection came late (sweatbrain seq 206-209): the reviewer was producing
        // output by the time the wait ran out, so there is nothing to retry.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = kickoff_env(&scratch, &ctx);
        let mux = scratch.unready_mux();
        mux.set_state_after(&reviewer_pane(), 2, AgentState::Working);

        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        assert!(escalations(&ctx).is_empty(), "{:?}", escalations(&ctx));
    }

    #[test]
    fn a_kickoff_card_names_its_request_when_the_task_has_more_than_one() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = kickoff_env(&scratch, &ctx);
        let mux = scratch.unready_mux();
        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));
        let again = ReviewRequest {
            again: true,
            recovery: None,
            ..request(false)
        };
        review(&mux, &env, &again).unwrap_or_else(|err| panic!("{err}"));

        let escalations = escalations(&ctx);
        assert_eq!(escalations.len(), 2, "{escalations:?}");
        assert_eq!(escalations[0].1, "review kickoff not delivered");
        assert!(
            escalations[1]
                .1
                .starts_with("review kickoff not delivered (review request #"),
            "{:?}",
            escalations[1].1
        );
        assert!(
            escalations[1].2.contains("ms in all"),
            "the card states how long it waited: {:?}",
            escalations[1].2
        );
    }

    /// A claude reviewer's environment with a private HOME, so the trust entry
    /// goes to a temp file and never the person's `~/.claude.json`.
    fn claude_review_env<'a>(scratch: &Scratch, ctx: &'a Ctx) -> ReviewEnv<'a> {
        let mut claude = fake_prompt_spec("claude", "anthropic");
        claude.blocking_prompts = vec![BlockingPrompt {
            name: "folder trust".to_string(),
            pattern: "Is this a project you created or one you trust".to_string(),
            also: Vec::new(),
            lines: None,
            answer: None,
        }];
        let mut env = scratch.review_env_with(
            ctx,
            Some("claude/m1"),
            vec![
                Program {
                    spec: fake_spec("sh", "pi"),
                    installed: true,
                },
                Program {
                    spec: claude,
                    installed: true,
                },
            ],
        );
        env.spawn.base_env.insert(
            "HOME".to_string(),
            scratch.home.path().display().to_string(),
        );
        env
    }

    #[test]
    fn a_claude_reviewers_packet_folder_is_trusted_before_it_starts() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = claude_review_env(&scratch, &ctx);
        let mux = scratch.mux();

        let report = review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        let config = scratch.home.path().join(".claude.json");
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        let key = real_dir(&report.dir).display().to_string();
        assert_eq!(
            doc["projects"][&key]["hasTrustDialogAccepted"], true,
            "{doc}"
        );
    }

    #[test]
    fn a_kickoff_stuck_on_the_trust_prompt_says_so_plainly() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = claude_review_env(&scratch, &ctx);
        let mux = scratch.unready_mux();
        mux.set_screen(
            &reviewer_pane(),
            "Is this a project you created or one you trust?\n  > 1. Yes, I trust",
        );

        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        let escalations = escalations(&ctx);
        assert_eq!(escalations.len(), 1, "{escalations:?}");
        assert_eq!(
            escalations[0].1,
            "review kickoff not delivered: claude is asking to trust the folder"
        );
        assert!(prompts(&mux).is_empty(), "nothing may be typed over it");
    }

    #[test]
    fn a_second_review_of_the_same_attempt_is_refused() {
        // One attempt has one reviewer at a time: a second plain review would
        // record a second request and lose the tab the first one opened.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.mux();
        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        let err = review(&mux, &env, &request(false)).expect_err("the review is already out");
        let message = format!("{err}");
        assert!(
            message.contains("already has a review requested"),
            "{message}"
        );
        assert!(message.contains("--again"), "{message}");
        assert_eq!(opened_tabs(&mux).len(), 1, "no second reviewer is opened");
        assert_eq!(
            recorded_reviews(&ctx).len(),
            1,
            "the first request is the only one recorded"
        );
    }

    #[test]
    fn a_brief_whose_first_delivery_fails_is_retried_once() {
        // A CLI that is not yet detected as an agent misses the first brief:
        // the second delivery, a moment later, finds it ready and lands. A lost
        // first delivery is a start-up race, not something to escalate.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.unready_mux();
        let pane = reviewer_pane();
        // Unknown for the first poll, an idle agent from the retry on.
        mux.set_state_after(&pane, 1, AgentState::Idle);

        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        let delivered = prompts(&mux);
        assert_eq!(
            delivered.len(),
            1,
            "the retried brief lands once: {delivered:?}"
        );
        assert!(delivered[0].contains("# REVIEW "), "{delivered:?}");
        let landed = mux.calls().into_iter().find_map(|call| match call {
            Call::Write(pane, _, _) => Some(pane),
            _ => None,
        });
        assert_eq!(
            landed,
            Some(reviewer_pane()),
            "the brief landed in the reviewer's tab, so the scripted pane is its root pane"
        );
        assert_eq!(
            detection_polls(&mux),
            2,
            "one detection attempt for the first delivery and one for the retry"
        );
        assert!(
            escalations(&ctx).is_empty(),
            "a brief the retry delivered escalates nothing: {:?}",
            escalations(&ctx)
        );
    }

    #[test]
    fn a_brief_that_fails_twice_is_escalated_once() {
        // The reviewer's pane never becomes an agent, so neither the first
        // delivery nor the retry lands: the human hears about it once, with the
        // reason the last attempt gave.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.unready_mux();

        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));

        let escalations = escalations(&ctx);
        assert_eq!(
            escalations.len(),
            1,
            "exactly one escalation: {escalations:?}"
        );
        let (task, body, default_action) = &escalations[0];
        assert_eq!(task.as_deref(), Some("T1"));
        assert_eq!(body, "review brief not delivered");
        assert!(
            default_action.starts_with(
                "press Retry review on the task in the Tasks pane, which closes the reviewer tab \
                 and delivers the review brief again (the agent was not detected within 0 ms; \
                 tried for "
            ) && default_action.ends_with(" ms in all); never type into the reviewer's tab"),
            "{default_action}"
        );
        assert_eq!(
            detection_polls(&mux),
            3,
            "the brief was retried exactly once, then the escalation looked once more at the pane"
        );
        assert!(prompts(&mux).is_empty(), "nothing may be typed in");
    }

    /// A review request that restarts the review it replaces.
    fn restart() -> ReviewRequest {
        ReviewRequest {
            task: "T1".to_string(),
            degraded: false,
            again: true,
            recovery: None,
        }
    }

    /// Writes `T1`'s `findings.json` and ages it by `age`, so a test says
    /// whether the watch would already have read it.
    fn wrote_findings(env: &ReviewEnv<'_>, text: &str, age: Duration) -> PathBuf {
        let path = findings_path(&env.reviews_dir, &env.spawn.run, "T1", 1);
        std::fs::create_dir_all(path.parent().unwrap_or(&env.reviews_dir))
            .unwrap_or_else(|err| panic!("{err}"));
        std::fs::write(&path, text).unwrap_or_else(|err| panic!("{err}"));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap_or_else(|err| panic!("{err}"));
        // A settled file was written after the review was requested: a
        // future mtime reads as settled and is never before the request.
        let written = if age >= shprd_core::review::FINDINGS_SETTLE {
            SystemTime::now() + Duration::from_secs(60)
        } else {
            SystemTime::now() - age
        };
        file.set_modified(written)
            .unwrap_or_else(|err| panic!("{err}"));
        path
    }

    /// A findings file a reviewer wrote and finished: one minor finding.
    const WRITTEN_FINDINGS: &str = r#"[{"severity":"minor","title":"a nit","location":null,
        "detail":"worth a look"}]"#;

    /// Every tab the host was asked to close, oldest first.
    fn closed_tabs(mux: &FakeMux) -> Vec<String> {
        mux.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::CloseTab(tab) => Some(tab.as_str().to_string()),
                _ => None,
            })
            .collect()
    }

    /// Every tab the host was asked to open, oldest first.
    fn opened_tabs(mux: &FakeMux) -> Vec<String> {
        mux.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Spawn(_, title, _, _, _) => Some(title),
                _ => None,
            })
            .collect()
    }

    /// The review requests the run log holds for `T1` attempt 1.
    fn recorded_reviews(ctx: &Ctx) -> Vec<shprd_core::state::ReviewRequest> {
        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        match state.tasks.get("T1").and_then(|task| task.latest_attempt()) {
            Some(attempt) => attempt.reviews.clone(),
            None => panic!("the attempt is missing"),
        }
    }

    #[test]
    fn a_restart_replaces_an_undelivered_reviewer() {
        // The first review's brief never lands, so the human would see the
        // escalation. A restart closes that reviewer, clears whatever it left
        // behind and hands the brief to a fresh tab, for the same attempt.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.unready_mux();
        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));
        let first = recorded_tab(&env, "T1", 1);
        assert_eq!(
            open_tabs(&mux, &env),
            vec![first.clone()],
            "the record names the tab the first review opened"
        );
        // A reviewer that got as far as writing a findings file leaves it in
        // the packet; a restart must not let the watchdog read it. The file is
        // aged past the settle window, because a fresh one may still be being
        // written: a restart refuses that case instead of clearing it.
        let findings = wrote_findings(&env, "[", Duration::from_secs(60));
        // The fresh reviewer's pane is an agent from its first poll.
        let fresh = PaneId::new("pane-2");
        mux.set_state_after(&fresh, 0, AgentState::Idle);

        let report = review(&mux, &env, &restart()).unwrap_or_else(|err| panic!("{err}"));

        assert_eq!(report.attempt, 1, "a restart keeps the attempt");
        assert_eq!(
            closed_tabs(&mux),
            vec![first.clone()],
            "the old reviewer's tab is the one closed"
        );
        let fresh_tab = recorded_tab(&env, "T1", 1);
        assert_ne!(fresh_tab, first, "the record names the new tab");
        assert_eq!(
            open_tabs(&mux, &env),
            vec![fresh_tab],
            "only the fresh reviewer is open, and the record names it"
        );
        assert_eq!(opened_tabs(&mux).len(), 2, "one reviewer tab per request");
        assert!(
            !findings.exists(),
            "a restart clears a partial findings file"
        );
        let brief = std::fs::read_to_string(&report.brief).unwrap_or_else(|err| panic!("{err}"));
        assert!(
            brief.contains("# REVIEW "),
            "the brief still points at the packet"
        );
        assert!(
            mux.calls()
                .into_iter()
                .any(|call| matches!(call, Call::Write(pane, text, _) if pane == fresh && text.contains("# REVIEW "))),
            "the brief is delivered to the fresh reviewer"
        );
        assert_eq!(
            recorded_reviews(&ctx).len(),
            2,
            "the restart records a second request for the same attempt"
        );
    }

    #[test]
    fn a_restart_after_a_verdict_is_refused() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.mux();
        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));
        let request = recorded_reviews(&ctx)
            .last()
            .cloned()
            .unwrap_or_else(|| panic!("the review request is missing"));
        // A verdict is the engine's to record, from the packet the reviewer
        // wrote: exactly what `verdict` records, which is what the restart sees.
        ctx.as_actor(Actor::Engine)
            .commit(EventKind::GatePassed {
                task: "T1".to_string(),
                attempt: 1,
                gate: REVIEW_GATE.to_string(),
                findings: Vec::new(),
                source: Some(ReviewSource {
                    reviewer: request.reviewer.clone(),
                    findings_sha256: "ba7816bf".to_string(),
                    request_seq: request.seq,
                }),
            })
            .unwrap_or_else(|err| panic!("{err}"));

        let err = review(&mux, &env, &restart()).expect_err("a decided review cannot restart");
        let message = format!("{err}");
        assert!(
            message.contains("already has a review verdict"),
            "{message}"
        );
        assert_eq!(opened_tabs(&mux).len(), 1, "no second reviewer tab opened");
        assert!(
            closed_tabs(&mux).is_empty(),
            "the decided reviewer stays open"
        );
    }

    /// Records a passing review verdict for the newest request, as the engine does.
    fn pass_review(ctx: &Ctx) {
        let request = recorded_reviews(ctx)
            .last()
            .cloned()
            .unwrap_or_else(|| panic!("the review request is missing"));
        ctx.as_actor(Actor::Engine)
            .commit(EventKind::GatePassed {
                task: "T1".to_string(),
                attempt: 1,
                gate: REVIEW_GATE.to_string(),
                findings: Vec::new(),
                source: Some(ReviewSource {
                    reviewer: request.reviewer.clone(),
                    findings_sha256: "ba7816bf".to_string(),
                    request_seq: request.seq,
                }),
            })
            .unwrap_or_else(|err| panic!("{err}"));
    }

    /// SHP-118: the card and the news offer a review of a passed task whose
    /// branch moved; it reviews the current head of the same attempt.
    #[test]
    fn a_passed_task_whose_branch_moved_is_reviewed_again_at_its_new_head() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.mux();
        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));
        pass_review(&ctx);
        // Nothing moved: the verdict covers the head, so a plain review is refused.
        let err = review(&mux, &env, &request(false)).expect_err("nothing moved");
        assert!(format!("{err}").contains("already has a review verdict"));

        let root = scratch.root();
        git(root, &["checkout", "-q", "feature/t1"]);
        std::fs::write(root.join("README.md"), "scratch\nand more change\n").unwrap();
        git(root, &["commit", "-q", "-a", "-m", "t1 more work"]);
        git(root, &["checkout", "-q", "main"]);
        let moved = Git::new(root).rev_parse("feature/t1").unwrap();

        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(state.tasks["T1"].status, TaskStatus::Passed);
        // The old review's findings are still on disk (they decided the old
        // head's verdict): they must not make the new review refuse.
        let old_findings = wrote_findings(&env, WRITTEN_FINDINGS, Duration::ZERO);
        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));
        assert!(
            !old_findings.exists(),
            "the old head's findings are cleared"
        );
        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        let task = &state.tasks["T1"];
        assert_eq!(task.status, TaskStatus::Reported, "the review is out again");
        assert_eq!(task.attempts.len(), 1, "the same attempt");
        assert_eq!(shprd_core::rules::reviewed_head(task), Some(moved.as_str()));
        assert_eq!(recorded_reviews(&ctx).len(), 2);
    }

    /// A restart never deletes findings the reviewer finished writing.
    ///
    /// The reviewer can be ahead of the watch: the file is written and valid,
    /// and the next tick will record its verdict. Deleting it would throw away
    /// a finished review, so the restart is refused and the file stays.
    #[test]
    fn a_restart_never_discards_written_findings() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.mux();
        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));
        let findings = wrote_findings(&env, WRITTEN_FINDINGS, Duration::ZERO);

        let err = review(&mux, &env, &restart()).expect_err("finished findings are not stale");

        assert_eq!(err.exit_code(), 2, "a refusal exits 2: {err}");
        let message = format!("{err}");
        assert!(
            message.contains("the reviewer already wrote its findings"),
            "{message}"
        );
        assert!(
            message.contains("the watchdog will record the verdict"),
            "{message}"
        );
        assert!(
            findings.exists(),
            "written findings must survive the refusal"
        );
        assert_eq!(opened_tabs(&mux).len(), 1, "no fresh reviewer is opened");
        assert!(
            closed_tabs(&mux).is_empty(),
            "the reviewer that wrote the findings stays open"
        );
    }

    /// A restart never clears a findings file the reviewer may still be writing.
    ///
    /// Inside the watch's settle window the file on disk is not yet the
    /// review's last word, so it is neither readable nor deletable: the restart
    /// is refused and the human is told to come back.
    #[test]
    fn a_restart_never_clears_a_file_still_being_written() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.mux();
        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));
        // Half a JSON array: a reviewer caught mid-write.
        let findings = wrote_findings(&env, "[", Duration::ZERO);

        let err = review(&mux, &env, &restart()).expect_err("a fresh file is still being written");

        assert_eq!(err.exit_code(), 2, "a refusal exits 2: {err}");
        let message = format!("{err}");
        assert!(
            message.contains("the reviewer is still writing its findings"),
            "{message}"
        );
        assert!(message.contains("try again shortly"), "{message}");
        assert!(findings.exists(), "a file mid-write must not be deleted");
        assert_eq!(opened_tabs(&mux).len(), 1, "no fresh reviewer is opened");
        assert!(
            closed_tabs(&mux).is_empty(),
            "the writing reviewer's tab stays open"
        );
    }

    /// A settled findings file that does not parse is the one a restart clears.
    ///
    /// The watch escalates that packet instead of deciding from it, so the
    /// review really has to be started over, and the file left by the reviewer
    /// it replaces must not be read as the new review's verdict.
    #[test]
    fn a_restart_clears_a_settled_invalid_packet() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.mux();
        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));
        let findings = wrote_findings(&env, "not json at all", Duration::from_secs(60));

        let report = review(&mux, &env, &restart()).unwrap_or_else(|err| panic!("{err}"));

        assert_eq!(report.attempt, 1, "a restart keeps the attempt");
        assert!(
            !findings.exists(),
            "a settled invalid file is cleared for the fresh reviewer"
        );
        assert_eq!(opened_tabs(&mux).len(), 2, "the fresh reviewer is opened");
    }

    #[test]
    fn a_restart_without_a_review_is_refused() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = scratch.review_env(&ctx, Some("codex/m1"));
        let mux = scratch.mux();

        let err = review(&mux, &env, &restart()).expect_err("there is no review to restart");
        let message = format!("{err}");
        assert!(message.contains("has no review to restart"), "{message}");
        assert!(opened_tabs(&mux).is_empty(), "no reviewer tab opened");
        assert!(!env.reviews_dir.exists(), "no packet may be written");
    }

    /// The shipped `data/harness` directory.
    fn harness_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/harness")
    }

    /// Every harness spec the data directory ships, parsed from its TOML.
    fn shipped_specs() -> Vec<HarnessSpec> {
        let mut specs = Vec::new();
        for entry in std::fs::read_dir(harness_dir()).unwrap_or_else(|err| panic!("{err}")) {
            let path = entry.unwrap_or_else(|err| panic!("{err}")).path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{err}"));
            let spec = toml::from_str::<HarnessSpec>(&text)
                .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
            specs.push(spec);
        }
        assert!(!specs.is_empty(), "no harness specs to check");
        specs
    }

    /// One shipped spec by harness id.
    fn shipped_spec(id: &str) -> HarnessSpec {
        shipped_specs()
            .into_iter()
            .find(|spec| spec.id == id)
            .unwrap_or_else(|| panic!("no shipped spec for {id}"))
    }

    #[test]
    fn no_reviewer_inherits_the_specs_auto_approval_flags() {
        // Auto-approval exists for unattended workers. A reviewer runs beside a
        // human and must never act unprompted, so no shipped spec's flag reaches
        // its argv, not even the one that only suppresses prompts.
        let mut checked = 0;
        for spec in shipped_specs() {
            let some = spec.launch.auto_approve.clone();
            let Some(auto) = some else { continue };
            if auto.is_empty() {
                continue;
            }
            checked += 1;
            let (argv, _) =
                reviewer_argv(&spec, Some("m1"), None, None, "brief", Path::new("b.md"))
                    .unwrap_or_else(|err| panic!("{}: {err}", spec.id));
            for flag in auto {
                assert!(
                    !argv.contains(&flag),
                    "the {} reviewer inherited {flag}: {argv:?}",
                    spec.id
                );
            }
        }
        assert!(checked > 0, "no shipped spec has auto-approval to check");
    }

    #[test]
    fn the_codex_reviewer_is_confined_to_its_packet() {
        // The packet directory is the reviewer's cwd, so a workspace-write
        // sandbox is what keeps a codex reviewer's writes out of the worktree.
        let spec = shipped_spec("codex");
        let (argv, _) = reviewer_argv(&spec, Some("m1"), None, None, "brief", Path::new("b.md"))
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(
            argv.windows(2)
                .any(|pair| pair == ["--sandbox".to_string(), "workspace-write".to_string()]),
            "the codex reviewer is not sandboxed: {argv:?}"
        );
    }

    /// The tab a review recorded, so a test names the tab it asserts about.
    fn recorded_tab(env: &ReviewEnv<'_>, task: &str, attempt: u32) -> String {
        let path = tab_record_path(&env.spawn.briefs_dir, &env.spawn.run, task, attempt);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("{err}"))
            .trim()
            .to_string()
    }

    /// Every tab the fake host still has open, across every space.
    ///
    /// A task's worker and reviewer share its own space, so "the space this
    /// suite means" is whichever one the task's labels made; listing them all
    /// is the simplest way to be right about it.
    fn open_tabs(mux: &FakeMux, env: &ReviewEnv<'_>) -> Vec<String> {
        let _ = env;
        let mut ids: Vec<String> = spawn::all_handles(mux)
            .unwrap_or_default()
            .into_iter()
            .map(|tab| tab.id.to_string())
            .collect();
        ids.sort();
        ids
    }

    /// Opens a review of `T1` on `ctx`'s run: its environment, host and tab.
    fn reviewed<'a>(scratch: &Scratch, ctx: &'a Ctx) -> (ReviewEnv<'a>, FakeMux, String) {
        let env = scratch.review_env(ctx, Some("codex/m1"));
        let mux = scratch.mux();
        review(&mux, &env, &request(false)).unwrap_or_else(|err| panic!("{err}"));
        let tab = recorded_tab(&env, "T1", 1);
        (env, mux, tab)
    }

    #[test]
    fn a_verdict_closes_the_reviewer_tab() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let (env, mux, tab) = reviewed(&scratch, &ctx);
        let findings = packet_dir(&env.reviews_dir, "t1", "T1", 1).join("findings.json");
        std::fs::write(&findings, "[]").unwrap_or_else(|err| panic!("{err}"));
        assert!(
            open_tabs(&mux, &env).contains(&tab),
            "the review left no tab for the verdict to close"
        );

        // The engine records the verdict, not the human default: only the
        // engine may turn a reviewer's packet into a gate result.
        let engine = Ctx::new(ctx.root.clone(), Actor::Engine, ctx.json, ctx.no_dagr);
        let outcome =
            crate::cmd::verdict::submit_verdict(&mux, &engine, Some(scratch.home.path()), "T1", 1)
                .unwrap_or_else(|err| panic!("{err}"));

        assert_eq!(outcome, crate::cmd::verdict::Outcome::Passed);
        assert!(
            !open_tabs(&mux, &env).contains(&tab),
            "the reviewer tab {tab} outlived its verdict"
        );
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        assert!(
            !packet.join(COPY_DIR).exists(),
            "the review copy outlived its verdict"
        );
        assert!(packet.join("findings.json").exists(), "findings must stay");
    }

    /// SHPR-23's contract on the fake host: a task's worker and its reviewer
    /// start with no space and no tab of their own, both are listed as agents
    /// (what `live_agents` is built from), and the one close a landing and a
    /// drop share stops both.
    #[test]
    fn a_worker_and_a_reviewer_have_no_tab_and_stop_on_land_or_drop() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let (env, mux, reviewer_handle) = reviewed(&scratch, &ctx);
        let space = spawn::agent_space(&mux, &env.spawn).unwrap_or_else(|err| panic!("{err}"));
        let worker = mux
            .spawn_agent(&shprd_mux::AgentLaunch {
                space: &space.id,
                title: "sh·T1",
                argv: &[],
                env: &[],
                cwd: scratch.root(),
                role: shprd_mux::AgentRole::Worker,
                task: Some("T1"),
                program: "sh",
                parent: None,
            })
            .unwrap_or_else(|err| panic!("{err}"));
        std::fs::write(
            spawn::tab_path(&env.spawn.briefs_dir, &env.spawn.run, "T1", 1),
            worker.id.to_string(),
        )
        .unwrap_or_else(|err| panic!("{err}"));

        // No space but the repository's, and no tab in it.
        let spaces = mux.list_spaces().unwrap_or_default();
        assert_eq!(spaces.len(), 1, "{spaces:?}");
        assert_eq!(spaces[0].name, spawn::repo_space_name(&scratch.repo_name()));
        assert!(mux.list_tabs(&spaces[0].id).unwrap_or_default().is_empty());
        // Both are listed, with their roles and their task.
        let listed = mux.list_agents().unwrap_or_default();
        let roles: Vec<(&str, Option<&str>)> = listed
            .iter()
            .map(|agent| (agent.role.as_str(), agent.task.as_deref()))
            .collect();
        assert!(roles.contains(&("worker", Some("T1"))), "{roles:?}");
        assert!(roles.contains(&("reviewer", Some("T1"))), "{roles:?}");
        assert!(open_tabs(&mux, &env).contains(&reviewer_handle));

        // A landing and a drop both close through this one function.
        spawn::stop_task_agents(&mux, &env.spawn.briefs_dir, &env.spawn.run, "T1")
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(
            mux.list_agents().unwrap_or_default().is_empty(),
            "both agents were stopped"
        );
    }

    #[test]
    fn a_vanished_reviewer_tab_is_already_closed() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let (env, mux, tab) = reviewed(&scratch, &ctx);
        // A human closed the tab before the verdict: the state the close wants.
        mux.close_tab(&shprd_mux::TabId::new(&tab))
            .unwrap_or_else(|err| panic!("{err}"));
        close_reviewer(&mux, &env.spawn.briefs_dir, &env.spawn.run, "T1", 1)
            .unwrap_or_else(|err| panic!("{err}"));
        // An attempt with no record at all has nothing to close either.
        close_reviewer(&mux, &env.spawn.briefs_dir, &env.spawn.run, "T1", 2)
            .unwrap_or_else(|err| panic!("{err}"));
    }

    #[test]
    fn run_end_closes_the_reviewer_and_worker_tabs() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let (env, mux, reviewer) = reviewed(&scratch, &ctx);
        // A worker's record sits beside the reviewer's in the same run folder:
        // both are tabs this run opened, so run end closes both.
        let space = spawn::agent_space(&mux, &env.spawn).unwrap_or_else(|err| panic!("{err}"));
        let worker = mux
            .spawn(&space.id, "worker", &[], &[], scratch.root())
            .unwrap_or_else(|err| panic!("{err}"));
        std::fs::write(
            spawn::tab_path(&env.spawn.briefs_dir, &env.spawn.run, "T1", 1),
            worker.id.to_string(),
        )
        .unwrap_or_else(|err| panic!("{err}"));

        assert!(
            open_tabs(&mux, &env).contains(&reviewer),
            "the run has no reviewer tab to end"
        );
        // The task is only reported, so the run ends the one way it can with
        // work still in it: abandoned, which is what closes its tabs.
        crate::cmd::run::finish(
            &mux,
            &ctx,
            Some(scratch.home.path()),
            crate::cmd::run::EndRun::finish(true, true),
        )
        .unwrap_or_else(|err| panic!("{err}"));

        let open = open_tabs(&mux, &env);
        assert!(
            !open.contains(&reviewer),
            "a reviewer tab outlived the run: {open:?}"
        );
        assert!(
            !open.contains(&worker.id.to_string()),
            "a worker tab outlived the run: {open:?}"
        );
    }

    #[test]
    fn the_reviewer_fallback_reviews_when_the_main_reviewer_cannot() {
        let mut role = settings_reviewer(
            "[roles.reviewer]\nagent = \"claude\"\nfallback = [\"codex/gpt-5\"]\n",
        );
        assert_eq!(role.fallbacks.len(), 1);
        assert_eq!(role.fallbacks[0].agent_ref(), "codex/gpt-5");
        // Claude Code wrote it: the Claude reviewer cannot, so the fallback does.
        let programs = family_programs();
        let chosen = choose_reviewer(&role, "claude", None, &programs, false)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(chosen.agent, "codex");
        assert_eq!(chosen.model.as_deref(), Some("gpt-5"));
        let note = chosen.note.unwrap_or_default();
        assert!(note.contains("fallback reviewer `codex/gpt-5`"), "{note}");

        // A different author: the main reviewer stands, the fallback is unused.
        let chosen = choose_reviewer(&role, "codex", None, &programs, false)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(chosen.agent, "claude");
        assert!(chosen.note.is_none());

        // A main reviewer that is not installed here gives way too.
        let mut missing = family_programs();
        for program in &mut missing {
            if program.spec.id == "claude" {
                program.installed = false;
            }
        }
        let chosen = choose_reviewer(
            &role,
            "pi",
            Some("deepseek/deepseek-v4.1-flash"),
            &missing,
            false,
        )
        .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            chosen.agent, "codex",
            "the main reviewer's CLI is not installed"
        );

        // No fallback: the refusal is the main reviewer's own.
        role.fallbacks.clear();
        assert!(choose_reviewer(&role, "claude", None, &programs, false).is_err());
    }

    /// A spent account or limit never retries the same reviewer: it fails over
    /// to the next program at once, skipping every program already tried.
    #[test]
    fn a_spent_reviewer_fails_over_at_once() {
        use shprd_core::review::Recovery;
        let request = |note: Option<&str>| shprd_core::state::ReviewRequest {
            reviewer: "codex".to_owned(),
            degraded: false,
            note: note.map(str::to_owned),
            head: None,
            seq: 1,
            at_ms: 0,
        };
        let mut reviews = vec![request(None)];
        assert_eq!(
            quota_recovery(&reviews, "codex"),
            Recovery::Failover {
                tried: vec!["codex".to_owned()]
            }
        );
        // The next program is spent too: both are skipped, never codex again.
        reviews.push(request(Some(
            "review moved to GLM (pi) because codex is out of quota",
        )));
        reviews.push(shprd_core::state::ReviewRequest {
            reviewer: "pi".to_owned(),
            ..request(Some(
                "review moved to GLM (pi) because codex is out of quota",
            ))
        });
        let Recovery::Failover { tried } = quota_recovery(&reviews, "pi") else {
            panic!("a spent reviewer never retries");
        };
        assert!(tried.contains(&"codex".to_owned()) && tried.contains(&"pi".to_owned()));
    }

    /// A review that failed to run is retried on the same reviewer once, then
    /// moves to the next program, and only with none left comes back as a
    /// failure for the person.
    #[test]
    fn a_failed_review_retries_once_then_fails_over_then_gives_up() {
        use shprd_core::review::{Recovery, next_recovery};
        let role = settings_reviewer(
            "[roles.reviewer]\nagent = \"claude\"\nfallback = [\"codex/gpt-5\"]\n",
        );
        let programs = family_programs();
        // A pi author: claude reviews first.
        let author = ("pi", Some("deepseek/deepseek-v4.1-flash"));
        let first = choose_reviewer(&role, author.0, author.1, &programs, false)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(first.agent, "claude");

        let request = |reviewer: &str, note: Option<&str>| shprd_core::state::ReviewRequest {
            reviewer: reviewer.to_owned(),
            degraded: false,
            note: note.map(str::to_owned),
            head: None,
            seq: 1,
            at_ms: 0,
        };
        // Its first run fails: the same reviewer is tried once more.
        let mut reviews = vec![request("claude", None)];
        assert_eq!(next_recovery(&reviews), Recovery::Retry);
        reviews.push(request(
            "claude",
            Some("review retried on claude because it finished without a verdict"),
        ));
        // The retry succeeding is a verdict: nothing else is asked of it. The
        // retry failing too moves the review on, skipping what already failed.
        let Recovery::Failover { tried } = next_recovery(&reviews) else {
            panic!("a failed retry fails over");
        };
        assert_eq!(tried, ["claude"]);
        let mut next = role.clone();
        for agent in &tried {
            next.dry.push(DryProgram {
                agent: agent.clone(),
                reason: String::from(FAILED_REASON),
                until_ms: None,
            });
        }
        let second = choose_reviewer(&next, author.0, author.1, &programs, false)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            second.agent, "codex",
            "the next program in the list reviews"
        );

        // That fails too: every program was tried, so nobody is left.
        reviews.push(request("codex", Some("review moved to codex because x")));
        let Recovery::Failover { tried } = next_recovery(&reviews) else {
            panic!("a failed failover fails over again");
        };
        assert_eq!(tried, ["claude", "codex"]);
        let mut none = role.clone();
        for agent in &tried {
            none.dry.push(DryProgram {
                agent: agent.clone(),
                reason: String::from(FAILED_REASON),
                until_ms: None,
            });
        }
        let err = choose_reviewer(&none, author.0, author.1, &programs, false)
            .err()
            .map(|err| err.to_string())
            .unwrap_or_default();
        assert!(err.contains(NO_REVIEWER_LEFT), "{err}");
        assert!(err.contains("claude could not finish the review"), "{err}");

        // A person's own `review again` starts the count over.
        reviews.push(request("claude", None));
        assert_eq!(next_recovery(&reviews), Recovery::Retry);
    }

    #[test]
    fn the_legacy_roster_reviewer_reviews_and_the_agents_line_is_only_a_fallback() {
        let mut loaded = Loaded::default();
        loaded.file = File::parse(
            "[roles.reviewer]\nperm = \"read-only\"\nagents = [\"pi|Command Code/z-ai/glm-5.3-flash|||read-only\"]\n",
        )
        .unwrap_or_else(|err| panic!("{err}"));
        loaded.file.legacy =
            toml::from_str::<ConfigLayer>("[roster]\nreviewer = \"codex/gpt-6-luna\"\n")
                .unwrap_or_else(|err| panic!("{err}"))
                .settings_projection();
        let role = ReviewerRole::resolved(
            &loaded
                .resolve(None)
                .role(REVIEWER_ROLE)
                .unwrap_or_else(|| panic!("no role")),
        );
        let programs = family_programs();
        let chosen = choose_reviewer(&role, "claude", Some("sonnet"), &programs, false)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(chosen.agent, "codex");
        // No fallback ran: the only note is the passed-over read-only mode.
        assert!(
            chosen
                .card_note
                .as_deref()
                .is_none_or(|note| note.contains("passed over") && !note.contains("instead")),
            "{:?}",
            chosen.card_note
        );
        // Whenever a fallback reviews, the card says why.
        let mut role = role;
        role.agent = Some(Sourced::new("nosuch".to_owned(), Source::Legacy));
        role.model = None;
        let programs_all = family_programs();
        if let Ok(chosen) = choose_reviewer(&role, "claude", Some("sonnet"), &programs_all, false) {
            assert!(
                chosen
                    .card_note
                    .as_deref()
                    .is_some_and(|n| n.contains("reviews instead")),
                "a fallback records why: {:?}",
                chosen.card_note
            );
        }
    }

    #[test]
    fn reviewer_lines_are_tried_in_order() {
        // The new shape: `agents` holds the lines after the first.
        let role = settings_reviewer(
            "[roles.reviewer]\nagent = \"claude\"\nagents = [\"claude|||\", \"codex|gpt-5||\", \"pi||\"]\n",
        );
        assert_eq!(role.fallbacks.len(), 2, "a repeated program is one line");
        assert_eq!(role.fallbacks[0].agent_ref(), "codex/gpt-5");
        let programs = family_programs();
        let chosen = choose_reviewer(&role, "claude", None, &programs, false)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(chosen.agent, "codex");
    }

    /// Codex's own words when its account is spent, as its pane shows them.
    const CODEX_PANE: &str = "\u{2022} Working on the review\n\nERROR: You've hit your usage limit. \
         Upgrade to Plus to continue using Codex, or try again at Dec 18th, 2026 6:50 AM.\n\n\
         gpt-6-luna \u{b7} 100% context left";

    /// The person's own settings: a reviewer list of one `pi` GLM line and no
    /// `agent`, over an old `config.toml` that still names `codex`.
    fn glm_only_reviewer() -> ReviewerRole {
        let layer: ConfigLayer = toml::from_str("[roster]\nreviewer = \"codex/gpt-6-luna\"\n")
            .unwrap_or_else(|e| panic!("{e}"));
        let mut loaded = Loaded::default();
        loaded.file = File::parse(
            "[roles.reviewer]\nperm = \"auto\"\nagents = [\"pi|Command Code/z-ai/glm-5.3-flash|||read-only\"]\n",
        )
        .unwrap_or_else(|err| panic!("{err}"));
        loaded.file.legacy = layer.settings_projection();
        ReviewerRole::resolved(
            &loaded
                .resolve(None)
                .role(REVIEWER_ROLE)
                .unwrap_or_else(|| panic!("the reviewer role is missing")),
        )
    }

    #[test]
    fn the_old_roster_reviewer_is_the_main_one_and_the_agents_list_only_falls_back() {
        let role = glm_only_reviewer();
        assert_eq!(role.agent(), Some("codex"), "the resolved main reviewer");
        assert_eq!(role.fallbacks.len(), 1, "{:?}", role.fallbacks);
        assert_eq!(role.fallbacks[0].agent, "pi");
        let programs = family_programs();
        let chosen = choose_reviewer(&role, "claude", Some("sonnet"), &programs, false)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(chosen.agent, "codex");
        assert!(chosen.card_note.is_none(), "the main reviewer needs no why");
        // Out of quota: the fallback reviews and the card says why.
        let mut spent = role.clone();
        spent.dry = vec![DryProgram {
            agent: "codex".into(),
            reason: "out of quota: usage limit".into(),
            until_ms: None,
        }];
        let chosen = choose_reviewer(&spent, "claude", Some("sonnet"), &programs, false)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(chosen.agent, "pi");
        assert!(
            chosen.card_note.as_deref().is_some_and(
                |n| n.contains("codex is out of quota") && n.contains("reviews instead")
            ),
            "{:?}",
            chosen.card_note
        );
    }

    #[test]
    fn the_first_of_agents_is_the_reviewer_when_no_agent_is_set() {
        let role = settings_reviewer(
            "[roles.reviewer]\nagents = [\"codex|gpt-6-luna||\", \"pi|Command Code/z-ai/glm-5.3-flash||\"]\n",
        );
        assert_eq!(role.agent(), Some("codex"));
        assert_eq!(role.fallbacks.len(), 1);
        assert_eq!(role.fallbacks[0].agent, "pi");
    }

    #[test]
    fn a_reviewer_out_of_quota_is_skipped_for_the_next_line_with_a_plain_note() {
        let mut role = settings_reviewer(
            "[roles.reviewer]\nagents = [\"codex|gpt-6-luna||\", \"pi|Command Code/z-ai/glm-5.3-flash||\"]\n",
        );
        let reset = shprd_agents::exhausted::reset_at_ms(CODEX_PANE).expect("a reset time");
        role.dry = vec![DryProgram {
            agent: "codex".into(),
            reason: "out of quota: usage limit".into(),
            until_ms: Some(reset),
        }];
        let programs = family_programs();
        let chosen = choose_reviewer(
            &role,
            "pi",
            Some("deepseek/deepseek-v4.1-flash"),
            &programs,
            false,
        )
        .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(chosen.agent, "pi");
        assert_eq!(
            chosen.card_note.as_deref(),
            Some("codex is out of quota until Dec 18; GLM (pi) reviews instead")
        );
        // Nobody else in the list can review: one plain refusal.
        role.fallbacks.clear();
        let err = choose_reviewer(
            &role,
            "pi",
            Some("deepseek/deepseek-v4.1-flash"),
            &programs,
            false,
        )
        .err()
        .map(|err| err.to_string())
        .unwrap_or_default();
        assert!(
            err.contains(NO_REVIEWER_LEFT) && err.contains("codex is out of quota until Dec 18"),
            "{err}"
        );
    }

    /// Every entry of `roles.reviewer.agents` out of quota: no program is
    /// started, and the one refusal names each limit and when it resets.
    #[test]
    fn every_reviewer_out_of_quota_names_each_limit_and_its_reset() {
        let mut role = settings_reviewer(
            "[roles.reviewer]\nagents = [\"codex|gpt-6-luna||\", \"pi|Command Code/z-ai/glm-5.3-flash||\"]\n",
        );
        let reset = shprd_agents::exhausted::reset_at_ms(CODEX_PANE).expect("a reset time");
        role.dry = ["codex", "pi"]
            .map(|agent| DryProgram {
                agent: agent.into(),
                reason: "out of quota: usage limit".into(),
                until_ms: Some(reset),
            })
            .to_vec();
        let err = choose_reviewer(&role, "claude", Some("sonnet"), &family_programs(), false)
            .err()
            .map(|err| err.to_string())
            .unwrap_or_default();
        assert!(
            err.contains(NO_REVIEWER_LEFT)
                && err.contains("codex is out of quota until Dec 18")
                && err.contains("pi is out of quota until Dec 18"),
            "{err}"
        );
    }

    /// A rate-limited entry is skipped for the next entry of the list, even
    /// when that entry names the same program with another model.
    #[test]
    fn a_failed_entry_moves_the_review_to_the_next_model_of_the_same_program() {
        let mut role = settings_reviewer(
            "[roles.reviewer]\nagents = [\"pi|Command Code/z-ai/glm-5.3-flash||\", \"pi|Command Code/deepseek/deepseek-v4.1-flash||\"]\n",
        );
        let programs = family_programs();
        let first = choose_reviewer(&role, "claude", Some("sonnet"), &programs, false)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(first.agent, "pi");
        let glm = entry_key(&first.agent, first.model.as_deref());
        assert!(glm.contains("glm"), "{glm}");
        role.failed = vec![FailedEntry {
            key: glm.clone(),
            sentence: format!("{glm} is rate-limited"),
        }];
        let next = choose_reviewer(&role, "claude", Some("sonnet"), &programs, false)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(next.agent, "pi");
        assert!(
            next.model
                .as_deref()
                .is_some_and(|m| m.contains("deepseek")),
            "{:?}",
            next.model
        );
        assert!(
            next.card_note
                .as_deref()
                .is_some_and(|n| n.contains("rate-limited") && n.contains("reviews instead")),
            "{:?}",
            next.card_note
        );
        // Both entries failed: nobody is left, and both limits are named.
        role.failed.push(FailedEntry {
            key: entry_key(&next.agent, next.model.as_deref()),
            sentence: String::from("the deepseek entry is out of quota until Dec 18"),
        });
        let err = choose_reviewer(&role, "claude", Some("sonnet"), &programs, false)
            .err()
            .map(|err| err.to_string())
            .unwrap_or_default();
        assert!(
            err.contains(NO_REVIEWER_LEFT)
                && err.contains("is rate-limited")
                && err.contains("out of quota until Dec 18"),
            "{err}"
        );
    }

    /// A provider error or a rate limit never retries: the step is a failover
    /// that skips the program just tried.
    #[test]
    fn a_rate_limited_reviewer_never_gets_the_retry() {
        use shprd_core::review::Recovery;
        assert_eq!(
            quota_recovery(&[], "pi"),
            Recovery::Failover {
                tried: vec!["pi".to_owned()]
            }
        );
    }

    #[test]
    fn a_spent_pane_needs_a_second_signal() {
        use shprd_agents::quota::QuotaState;
        use shprd_watch::records::ErrorKind;
        // A reviewer that wrote "rate limit" in its last turn: nothing agrees.
        assert!(!corroborates(None, None));
        assert!(!corroborates(
            Some(ErrorKind::Overloaded),
            Some(QuotaState::Ok)
        ));
        assert!(!corroborates(None, Some(QuotaState::Unknown)));
        // Its own record, or its quota probe, says it is spent.
        assert!(corroborates(Some(ErrorKind::Quota), None));
        assert!(corroborates(Some(ErrorKind::RateLimit), None));
        assert!(corroborates(Some(ErrorKind::Auth), None));
        assert!(corroborates(None, Some(QuotaState::Dry)));
        // A pane that only talks about rate limits is not a phrase at all.
        assert!(
            spent_pane(
                &[],
                "Summary: the change adds a rate limit to the API",
                false,
                0
            )
            .is_none()
        );
    }

    #[test]
    fn a_dry_mark_ends_at_the_time_the_cli_gave() {
        let mut state = shprd_core::state::RunState::default();
        state.agents.insert(
            "codex".into(),
            shprd_core::state::AgentInfo {
                dry: true,
                dry_until_ms: Some(1_000),
                dry_reason: Some("out of quota: usage limit".into()),
            },
        );
        assert_eq!(dry_programs(&state, 999).len(), 1);
        assert!(dry_programs(&state, 1_001).is_empty(), "past the reset");
    }

    #[test]
    fn codexs_usage_limit_pane_is_spent_and_a_diff_that_says_quota_is_not() {
        let now = 0;
        let spent = spent_pane(&[], CODEX_PANE, false, now).expect("codex is spent");
        assert!(spent.reason.starts_with("out of quota"), "{}", spent.reason);
        let day = spent.reset_at_ms.and_then(shprd_agents::exhausted::day_of);
        assert_eq!(day.as_deref(), Some("Dec 18"));
        // Still working: nothing is read.
        assert!(spent_pane(&[], CODEX_PANE, true, now).is_none());
        // A reviewer reading code that mentions a quota, far above the bottom.
        let diff = format!(
            "+ // the quota check: usage limit and credit\n{}\ndone reading\nthinking about it\nwriting findings\nstill here\nmore\nlast line",
            "x\n".repeat(3)
        );
        assert!(
            spent_pane(&[], &diff, false, now).is_none(),
            "content is not a verdict"
        );
        // A prompt echoed at the bottom is never a verdict.
        assert!(spent_pane(&[], "> check the usage limit wording", false, now).is_none());
        // A stale message (its printed reset has passed) is not a spent account.
        assert!(spent_pane(&[], CODEX_PANE, false, u64::MAX / 2).is_none());
        // Short words that are ordinary text are never a verdict.
        assert!(
            spent_pane(
                &[],
                "reviewing the billing quota code: 429 credit",
                false,
                now
            )
            .is_none()
        );
        // No time printed: a bounded cooldown, not for ever.
        let bare =
            spent_pane(&[], "ERROR: rate limit reached, slow down", false, 100).expect("rate");
        assert!(bare.reason.starts_with("rate-limited"));
        assert_eq!(bare.reset_at_ms, Some(100 + RATE_COOLDOWN_MS));
    }

    #[test]
    fn degraded_is_ignored_when_the_reviewer_is_independent() {
        // `--degraded` is a permission, not a claim. When the reviewer's family
        // is known and differs from the author's, the review is independent no
        // matter what the flag said, so the label would be a lie.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported_with(&ctx, "pi", Some("deepseek/deepseek-v4.1-flash"));
        let programs = family_programs();
        let chosen = choose_reviewer(
            &ReviewerRole::written("pi/claude/claude-opus-5-5", None),
            "pi",
            Some("deepseek/deepseek-v4.1-flash"),
            &programs,
            true,
        )
        .unwrap_or_else(|err| panic!("{err}"));
        assert!(
            !chosen.degraded,
            "--degraded must not mark an independent review"
        );
        let note = chosen
            .note
            .clone()
            .unwrap_or_else(|| panic!("the ignored flag is never mentioned"));
        assert!(note.contains("--degraded"), "{note}");

        let env = scratch.review_env_with(&ctx, Some("pi/claude/claude-opus-5-5"), programs);
        let mux = scratch.mux();
        let report = review(&mux, &env, &request(true)).unwrap_or_else(|err| panic!("{err}"));
        assert!(!report.degraded, "the report labels an independent review");
        let brief = std::fs::read_to_string(&report.brief).unwrap_or_else(|err| panic!("{err}"));
        assert!(!brief.contains(DEGRADED_LABEL), "{brief}");
    }

    /// Runs git in `dir`, asserting success, and returns trimmed stdout.
    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Commits a file in `dir`.
    fn commit_file(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), format!("{file}\n")).unwrap();
        git_ok(dir, &["add", "--", file]);
        git_ok(dir, &["commit", "-m", file]);
    }

    #[test]
    fn the_packet_diff_holds_only_the_tasks_own_commits_when_origin_is_ahead() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git_ok(temp.path(), &["init", "--bare", "origin.git"]);
        git_ok(&repo, &["init", "-b", "integration/m11"]);
        git_ok(&repo, &["config", "user.name", "tests"]);
        git_ok(&repo, &["config", "user.email", "tests@example.invalid"]);
        git_ok(&repo, &["config", "commit.gpgsign", "false"]);
        git_ok(&repo, &["remote", "add", "origin", "../origin.git"]);
        commit_file(&repo, "seed.txt");
        let seed = git_ok(&repo, &["rev-parse", "HEAD"]);
        // A pull request landed this on the forge only.
        commit_file(&repo, "landed.txt");
        git_ok(&repo, &["push", "-u", "origin", "integration/m11"]);
        git_ok(&repo, &["checkout", "-b", "task"]);
        commit_file(&repo, "own.txt");
        git_ok(&repo, &["branch", "-f", "integration/m11", &seed]);

        let (diff, head) = diff_against_merge_base(&repo, "integration/m11", "task").unwrap();
        assert!(diff.contains("own.txt"), "{diff}");
        assert!(!diff.contains("landed.txt"), "{diff}");
        // The head the review request records is the commit the diff ends at.
        assert_eq!(head, git_ok(&repo, &["rev-parse", "task"]));
    }

    /// A repo whose run base `stale` stopped at the seed while `main` moved on
    /// (an earlier task landed there), and a `task` branch cut from `main`.
    fn stale_base_repo(temp: &TempDir) -> PathBuf {
        let repo = temp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git_ok(&repo, &["init", "-b", "main"]);
        git_ok(&repo, &["config", "user.name", "tests"]);
        git_ok(&repo, &["config", "user.email", "tests@example.invalid"]);
        git_ok(&repo, &["config", "commit.gpgsign", "false"]);
        commit_file(&repo, "seed.txt");
        git_ok(&repo, &["branch", "stale"]);
        // An earlier task's work landed straight into main.
        commit_file(&repo, "earlier.txt");
        git_ok(&repo, &["checkout", "-b", "task"]);
        commit_file(&repo, "own.txt");
        repo
    }

    #[test]
    fn a_stale_run_base_does_not_put_other_tasks_work_in_the_diff() {
        let temp = TempDir::new().unwrap();
        let repo = stale_base_repo(&temp);
        // Against the recorded base, every earlier task's work is in the diff.
        let (stale, _) = diff_against_merge_base(&repo, "stale", "task").unwrap();
        assert!(stale.contains("earlier.txt"), "{stale}");
        // Against where the task lands, it is the task's own work alone.
        let forge = shprd_git::forge::FakeForge::new();
        forge.set_open_base("task", "main");
        let target = shprd_git::changed::landing_target(&forge, "task", "stale");
        assert_eq!(target, "main");
        let (diff, _) = diff_against_merge_base(&repo, &target, "task").unwrap();
        assert!(diff.contains("own.txt"), "{diff}");
        assert!(!diff.contains("earlier.txt"), "{diff}");
    }

    #[test]
    fn an_open_pull_request_on_another_base_decides_the_diff_base() {
        let temp = TempDir::new().unwrap();
        let repo = stale_base_repo(&temp);
        git_ok(&repo, &["branch", "release", "main"]);
        git_ok(&repo, &["checkout", "main"]);
        commit_file(&repo, "main-only.txt");
        git_ok(&repo, &["checkout", "task"]);
        let forge = shprd_git::forge::FakeForge::new();
        forge.set_open_base("task", "release");
        // The run's own target is main, but the pull request is into release.
        let target = shprd_git::changed::landing_target(&forge, "task", "main");
        assert_eq!(target, "release");
        let (diff, _) = diff_against_merge_base(&repo, &target, "task").unwrap();
        assert!(diff.contains("own.txt"), "{diff}");
        assert!(!diff.contains("main-only.txt"), "{diff}");
    }

    #[test]
    fn with_no_pull_request_the_run_target_is_the_diff_base() {
        let temp = TempDir::new().unwrap();
        let repo = stale_base_repo(&temp);
        let forge = shprd_git::forge::FakeForge::new();
        let target = shprd_git::changed::landing_target(&forge, "task", "main");
        assert_eq!(target, "main");
        let (diff, _) = diff_against_merge_base(&repo, &target, "task").unwrap();
        assert!(
            diff.contains("own.txt") && !diff.contains("earlier.txt"),
            "{diff}"
        );
    }

    #[test]
    fn the_contract_names_the_branch_the_diff_is_counted_against() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        let text = render_contract(&ContractInput {
            task: &state.tasks["T1"],
            asks: &[],
            proof_copies: &[],
            withheld_images: &[],
            protected: &[],
            delta_since: None,
            diff_base: Some("main"),
        });
        assert!(
            text.contains("merge base of this task's branch with `main`"),
            "{text}"
        );
    }

    #[test]
    fn the_packet_is_written_for_a_diff_outside_the_declared_paths() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git_ok(&repo, &["init", "-b", "integration/m11"]);
        git_ok(&repo, &["config", "user.name", "tests"]);
        git_ok(&repo, &["config", "user.email", "tests@example.invalid"]);
        git_ok(&repo, &["config", "commit.gpgsign", "false"]);
        commit_file(&repo, "seed.txt");
        git_ok(&repo, &["checkout", "-b", "task"]);
        // A task that declared some other folder changes a file outside it.
        commit_file(&repo, "elsewhere.txt");
        let (diff, _) = diff_against_merge_base(&repo, "integration/m11", "task").unwrap();
        assert!(diff.contains("elsewhere.txt"), "{diff}");
    }

    /// Writes a pi session record for the packet folder, aged past the settle
    /// window, whose last message is the assistant's `text`.
    fn pi_record_for(scratch: &Scratch, env: &mut ReviewEnv<'_>, text: &str) {
        pi_session(scratch, env, "2099-01-01_s1.jsonl", text, 120);
    }

    /// One named pi session for the packet folder, last written `age` seconds ago.
    fn pi_session(scratch: &Scratch, env: &mut ReviewEnv<'_>, name: &str, text: &str, age: u64) {
        use shprd_agents::transcript::{Roots, cwd_slug};
        env.spawn.transcript_roots = Roots::at(scratch.home.path());
        let packet = real_dir(&packet_dir(&env.reviews_dir, "t1", "T1", 1));
        std::fs::create_dir_all(&packet).unwrap();
        let slug = cwd_slug(shprd_agents::spec::TranscriptFormat::PiJsonl, &packet);
        let dir = scratch.home.path().join(".pi/agent/sessions").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let line = serde_json::json!({
            "type": "message",
            "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}
        });
        let file = dir.join(name);
        std::fs::write(&file, format!("{line}\n")).unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(age);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    fn pi_env<'a>(scratch: &Scratch, ctx: &'a Ctx) -> ReviewEnv<'a> {
        scratch.review_env_with(
            ctx,
            Some("pi"),
            vec![Program {
                spec: shipped_spec("pi"),
                installed: true,
            }],
        )
    }

    #[test]
    fn a_read_only_pi_reviewers_last_message_becomes_a_recorded_verdict() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = pi_env(&scratch, &ctx);
        let verdict = "```json\n[{\"severity\":\"major\",\"title\":\"t\",\"location\":\"a.rs:1\",\"detail\":\"d\"}]\n```";
        pi_record_for(
            &scratch,
            &mut env,
            &format!("Here is my review.\n{verdict}"),
        );
        // The reviewer's pane is still there but idle: the engine takes the verdict.
        let out = reviewer_ended(&env, "T1", 1, "pi", false);
        assert!(out.is_none(), "a verdict is not an ended review: {out:?}");
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        let findings = shprd_core::review::read_findings(&packet.join("findings.json"))
            .expect("findings.json is written and readable");
        assert_eq!(findings[0].title, "t");
        let marker = std::fs::read_to_string(packet.join("findings.collected")).unwrap();
        assert!(
            marker.contains("the engine wrote findings.json"),
            "{marker}"
        );
    }

    const VERDICT: &str = "```json\n[{\"severity\":\"major\",\"title\":\"t\",\"location\":\"a.rs:1\",\"detail\":\"d\"}]\n```";

    /// Stamps the review's request (its tab record) `secs` from now.
    fn request_at(env: &ReviewEnv<'_>, secs: i64) {
        let path = tab_record_path(&env.spawn.briefs_dir, &env.spawn.run, "T1", 1);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "tab\n").unwrap();
        let at = if secs >= 0 {
            std::time::SystemTime::now() + Duration::from_secs(secs.unsigned_abs())
        } else {
            std::time::SystemTime::now() - Duration::from_secs(secs.unsigned_abs())
        };
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    #[test]
    fn an_aborted_newest_session_falls_back_to_an_older_one_with_a_verdict() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = pi_env(&scratch, &ctx);
        request_at(&env, -3600);
        pi_session(&scratch, &mut env, "a_old.jsonl", VERDICT, 300);
        pi_session(&scratch, &mut env, "b_new.jsonl", "Operation aborted", 60);
        assert!(reviewer_ended(&env, "T1", 1, "pi", false).is_none());
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        let findings = shprd_core::review::read_findings(&packet.join("findings.json")).unwrap();
        assert_eq!(findings[0].title, "t");
    }

    #[test]
    fn a_session_from_before_the_request_is_ignored() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = pi_env(&scratch, &ctx);
        request_at(&env, 3600);
        pi_session(&scratch, &mut env, "a_old.jsonl", VERDICT, 300);
        assert!(matches!(
            reviewer_ended(&env, "T1", 1, "pi", false),
            None | Some(shprd_core::review::ReviewSwitch::Ended { .. })
        ));
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        assert!(!packet.join("findings.json").exists());
    }

    /// A task with a pi review requested, optionally with its stuck card raised.
    fn pi_review_waiting(scratch: &Scratch, ctx: &Ctx, stuck: bool) {
        scratch.reported(ctx);
        // The request stands from five minutes ago, as a real one does by the
        // time its reviewer has said anything: a session file a test backdates
        // would otherwise predate the request.
        struct Earlier;
        impl shprd_core::log::Clock for Earlier {
            fn now_ms(&self) -> u64 {
                shprd_core::log::Clock::now_ms(&shprd_core::log::SystemClock) - 300_000
            }
        }
        shprd_core::log::EventLog::open(&ctx.log_path)
            .unwrap_or_else(|err| panic!("{err}"))
            .append(
                Actor::Human,
                EventKind::ReviewRequested {
                    task: "T1".to_string(),
                    attempt: 1,
                    reviewer: "pi".to_string(),
                    degraded: false,
                    note: None,
                    head: None,
                },
                &Earlier,
            )
            .unwrap_or_else(|err| panic!("{err}"));
        if stuck {
            ctx.commit(EventKind::AskRaised {
                task: "T1".to_string(),
                ask: shprd_core::review::stuck_ask(1, 1),
                ask_kind: shprd_core::ask::AskKind::Question,
                text: "not finished after 30 minutes".to_string(),
                options: shprd_core::review::stuck_options(),
                created_at_ms: 1_000,
                expires_at_ms: None,
            })
            .unwrap_or_else(|err| panic!("{err}"));
        }
    }

    const FENCED_CLEAN: &str = "Done.\n```json\n[]\n```";

    #[test]
    fn a_verdict_said_after_the_stuck_card_is_collected_by_the_pass() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        pi_review_waiting(&scratch, &ctx, true);
        let mut env = pi_env(&scratch, &ctx);
        pi_record_for(&scratch, &mut env, FENCED_CLEAN);
        let state = ctx.state().unwrap();
        assert!(shprd_core::review::stuck_card_open(&state, "T1"));
        let waiting = vec![("T1".to_string(), 1, "pi".to_string())];
        let out = switch_exhausted_in(
            &FakeMux::default(),
            &ctx,
            scratch.home.path(),
            &env,
            &state,
            waiting,
            0,
        );
        assert!(out.is_empty(), "{out:?}");
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        assert!(packet.join("findings.json").exists());
        assert!(packet.join("findings.collected").exists());
    }

    /// SHP-83: a pi pane the host cannot read the state of (`Unknown`) that sits
    /// open after saying its whole verdict is collected from its record, with no
    /// stuck card and no pane exit.
    #[test]
    fn an_open_reviewer_pane_of_unknown_state_that_said_its_verdict_is_collected() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        pi_review_waiting(&scratch, &ctx, false);
        let mut env = pi_env(&scratch, &ctx);
        pi_record_for(&scratch, &mut env, FENCED_CLEAN);
        let mux = FakeMux::default().with_starter_tab();
        let space = mux
            .create_space(
                &spawn::repo_space_name(&scratch.repo_name()),
                scratch.root(),
            )
            .unwrap();
        let tab = mux.list_tabs(&space.id).unwrap().remove(0);
        mux.set_state(&tab.root_pane, shprd_mux::AgentState::Unknown);
        let record = tab_record_path(&env.spawn.briefs_dir, &env.spawn.run, "T1", 1);
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, tab.id.as_str()).unwrap();
        let state = ctx.state().unwrap();
        assert!(!shprd_core::review::stuck_card_open(&state, "T1"));
        let waiting = vec![("T1".to_string(), 1, "pi".to_string())];
        switch_exhausted_in(&mux, &ctx, scratch.home.path(), &env, &state, waiting, 0);
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        assert!(packet.join("findings.json").exists());
    }

    #[test]
    fn a_stuck_review_with_no_verdict_yet_collects_nothing() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        pi_review_waiting(&scratch, &ctx, true);
        let mut env = pi_env(&scratch, &ctx);
        pi_record_for(&scratch, &mut env, "still reading the diff");
        let state = ctx.state().unwrap();
        let waiting = vec![("T1".to_string(), 1, "pi".to_string())];
        switch_exhausted_in(
            &FakeMux::default(),
            &ctx,
            scratch.home.path(),
            &env,
            &state,
            waiting,
            0,
        );
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        assert!(!packet.join("findings.json").exists());
    }

    #[test]
    fn an_unfenced_json_verdict_at_the_end_of_a_message_is_collected() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = pi_env(&scratch, &ctx);
        pi_record_for(
            &scratch,
            &mut env,
            "Review done [see below].\n{\"findings\": [{\"severity\":\"major\",\"title\":\"raw\",\"location\":\"a.rs:1\",\"detail\":\"d\"}]}",
        );
        assert!(reviewer_ended(&env, "T1", 1, "pi", false).is_none());
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        let findings = shprd_core::review::read_findings(&packet.join("findings.json")).unwrap();
        assert_eq!(findings[0].title, "raw");
    }

    /// MA6: an idle, settled reviewer's non-empty verdict followed by a line of
    /// prose is collected; the same words after an empty verdict are not.
    #[test]
    fn an_idle_reviewers_findings_followed_by_prose_are_collected() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = pi_env(&scratch, &ctx);
        let verdict = "```json\n[{\"severity\":\"major\",\"title\":\"t\",\"location\":\"a.rs:1\",\"detail\":\"d\"}]\n```";
        pi_record_for(
            &scratch,
            &mut env,
            &format!("{verdict}\nLet me know if you want more."),
        );
        assert!(reviewer_ended(&env, "T1", 1, "pi", false).is_none());
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        let findings = shprd_core::review::read_findings(&packet.join("findings.json"))
            .expect("findings.json is written");
        assert_eq!(findings[0].title, "t");
        // An empty verdict then more words stays no verdict.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = pi_env(&scratch, &ctx);
        pi_record_for(
            &scratch,
            &mut env,
            "```json\n[]\n```\nNow checking the diff.",
        );
        let _ = reviewer_ended(&env, "T1", 1, "pi", false);
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        assert!(!packet.join("findings.json").exists());
    }

    /// MA7: a cut left in the packet folder by a session from before the
    /// request is not the fresh reviewer's, so it is not marked dry.
    #[test]
    fn an_old_sessions_limit_cut_does_not_make_the_fresh_reviewer_dry() {
        use shprd_agents::transcript::{Roots, cwd_slug};
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        // The request stands now; the cut below is stamped 2026-10-27.
        ctx.commit(EventKind::ReviewRequested {
            task: "T1".to_string(),
            attempt: 1,
            reviewer: "claude".to_string(),
            degraded: false,
            note: None,
            head: None,
        })
        .unwrap();
        let mut env = program_env(&scratch, &ctx, "claude");
        env.spawn.transcript_roots = Roots::at(scratch.home.path());
        let packet = real_dir(&packet_dir(&env.reviews_dir, "t1", "T1", 1));
        std::fs::create_dir_all(&packet).unwrap();
        let slug = cwd_slug(shprd_agents::spec::TranscriptFormat::ClaudeJsonl, &packet);
        let dir = scratch.home.path().join(".claude/projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let line = r#"{"timestamp":"2026-10-27T06:30:00Z","type":"assistant","isApiErrorMessage":true,"error":"rate_limit","message":{"role":"assistant","content":[{"type":"text","text":"Rate limit reached"}]}}"#;
        std::fs::write(dir.join("old.jsonl"), line).unwrap();
        let mux = shprd_mux::fake::FakeMux::default()
            .with_ready_agent()
            .with_starter_tab();
        let space = mux
            .create_space(
                &spawn::repo_space_name(&scratch.repo_name()),
                scratch.root(),
            )
            .unwrap();
        let tab = mux.list_tabs(&space.id).unwrap().remove(0);
        let record = tab_record_path(&env.spawn.briefs_dir, &env.spawn.run, "T1", 1);
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, tab.id.as_str()).unwrap();
        let state = ctx.state().unwrap();
        let out = switch_exhausted_in(
            &mux,
            &ctx,
            scratch.home.path(),
            &env,
            &state,
            vec![("T1".to_string(), 1, "claude".to_string())],
            shprd_core::log::Clock::now_ms(&shprd_core::log::SystemClock),
        );
        assert!(
            !ctx.state()
                .unwrap()
                .agents
                .get("claude")
                .is_some_and(|info| info.dry),
            "claude was marked dry from an old session's cut: {out:?}"
        );
    }

    /// A claude review on its engine failover whose reviewer sits open with a
    /// rate-limit error dated 2099 in its record; returns the pass's result with
    /// `dry_before` (the reset it was last dry until, if any) and `now_ms`.
    fn rate_limited_reviewer_pass(dry_before: Option<u64>, now_ms: u64) -> Option<u64> {
        use shprd_agents::transcript::{Roots, cwd_slug};
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        for note in [None, Some("review retried on claude because it was spent")] {
            ctx.commit(EventKind::ReviewRequested {
                task: "T1".to_string(),
                attempt: 1,
                reviewer: "claude".to_string(),
                degraded: false,
                note: note.map(str::to_owned),
                head: None,
            })
            .unwrap();
        }
        if let Some(until) = dry_before {
            ctx.commit(EventKind::Dry {
                agent: "claude".to_string(),
                reason: "rate-limited: 429".to_string(),
                reset_at_ms: Some(until),
            })
            .unwrap();
        }
        let mut env = program_env(&scratch, &ctx, "claude");
        env.spawn.transcript_roots = Roots::at(scratch.home.path());
        let packet = real_dir(&packet_dir(&env.reviews_dir, "t1", "T1", 1));
        std::fs::create_dir_all(&packet).unwrap();
        let slug = cwd_slug(shprd_agents::spec::TranscriptFormat::ClaudeJsonl, &packet);
        let dir = scratch.home.path().join(".claude/projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let line = r#"{"timestamp":"2099-01-01T00:00:00Z","type":"assistant","isApiErrorMessage":true,"error":"rate_limit","message":{"role":"assistant","content":[{"type":"text","text":"Rate limit reached"}]}}"#;
        std::fs::write(dir.join("open.jsonl"), line).unwrap();
        let mux = shprd_mux::fake::FakeMux::default()
            .with_ready_agent()
            .with_starter_tab();
        let space = mux
            .create_space(
                &spawn::repo_space_name(&scratch.repo_name()),
                scratch.root(),
            )
            .unwrap();
        let tab = mux.list_tabs(&space.id).unwrap().remove(0);
        let record = tab_record_path(&env.spawn.briefs_dir, &env.spawn.run, "T1", 1);
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, tab.id.as_str()).unwrap();
        let state = ctx.state().unwrap();
        switch_exhausted_in(
            &mux,
            &ctx,
            scratch.home.path(),
            &env,
            &state,
            vec![("T1".to_string(), 1, "claude".to_string())],
            now_ms,
        );
        ctx.state()
            .unwrap()
            .agents
            .get("claude")
            .and_then(|info| info.dry.then_some(info.dry_until_ms).flatten())
    }

    /// A real, fresh rate limit on the reviewer's own record marks its program
    /// dry (a 2099 error is newer than anything the program was dry until).
    #[test]
    fn a_fresh_rate_limit_in_the_reviewers_record_marks_the_program_dry() {
        let until = rate_limited_reviewer_pass(None, 4_070_908_800_000 + 1_000);
        assert_eq!(until, Some(4_070_908_800_000 + 1_000 + RATE_COOLDOWN_MS));
    }

    /// The error a reviewer left open on screen already locked the program out:
    /// when that cooldown ends the same error is read again and must not lock it
    /// out a second time (the false 429 lockout of pi).
    #[test]
    fn a_stale_error_on_an_open_reviewer_does_not_relock_the_program() {
        // Dry until after the error's own time; the cooldown has run out by `now`.
        let until = 4_100_000_000_000;
        let kept = rate_limited_reviewer_pass(Some(until), until + 1_000);
        assert_eq!(kept, Some(until), "the old window stands, no fresh one");
    }

    /// An error newer than the end of the last cooldown is a new failure.
    #[test]
    fn an_error_newer_than_the_last_cooldown_locks_the_program_again() {
        let until = 4_000_000_000_000;
        let now = 4_100_000_000_000;
        let kept = rate_limited_reviewer_pass(Some(until), now);
        assert_eq!(kept, Some(now + RATE_COOLDOWN_MS));
    }

    /// A claude review out for a while, its tab recorded when `with_tab`, and the
    /// pane that tab names.
    fn stuck_fixture<'a>(
        scratch: &'a Scratch,
        ctx: &'a Ctx,
        with_tab: bool,
    ) -> (
        shprd_mux::fake::FakeMux,
        ReviewEnv<'a>,
        Option<shprd_mux::PaneId>,
    ) {
        scratch.reported(ctx);
        ctx.commit(EventKind::ReviewRequested {
            task: "T1".to_string(),
            attempt: 1,
            reviewer: "claude".to_string(),
            degraded: false,
            note: None,
            head: None,
        })
        .unwrap();
        let env = program_env(scratch, ctx, "claude");
        let mux = shprd_mux::fake::FakeMux::default()
            .with_ready_agent()
            .with_starter_tab();
        let space = mux
            .create_space(
                &spawn::repo_space_name(&scratch.repo_name()),
                scratch.root(),
            )
            .unwrap();
        let tab = mux.list_tabs(&space.id).unwrap().remove(0);
        if with_tab {
            let record = tab_record_path(&env.spawn.briefs_dir, &env.spawn.run, "T1", 1);
            std::fs::create_dir_all(record.parent().unwrap()).unwrap();
            std::fs::write(&record, tab.id.as_str()).unwrap();
        }
        (mux, env, with_tab.then_some(tab.root_pane))
    }

    fn seen() -> std::sync::Mutex<std::collections::BTreeMap<String, u64>> {
        std::sync::Mutex::new(std::collections::BTreeMap::new())
    }

    #[test]
    fn a_stuck_review_whose_reviewer_is_still_working_raises_nothing() {
        use shprd_server::StuckVerdict;
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let (mux, env, pane) = stuck_fixture(&scratch, &ctx, true);
        mux.set_state(&pane.unwrap(), shprd_mux::AgentState::Working);
        let seen = seen();
        for _ in 0..3 {
            assert_eq!(
                probe_stuck_in(
                    &mux,
                    &ctx,
                    scratch.home.path(),
                    &env,
                    ("T1", 1, "claude"),
                    &seen
                ),
                StuckVerdict::Alive
            );
        }
        // Nothing was restarted: still the one request.
        let state = ctx.state().unwrap();
        assert_eq!(state.tasks["T1"].latest_attempt().unwrap().reviews.len(), 1);
    }

    #[test]
    fn a_stuck_review_whose_output_still_changes_raises_nothing() {
        use shprd_server::StuckVerdict;
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let (mux, env, pane) = stuck_fixture(&scratch, &ctx, true);
        let pane = pane.unwrap();
        mux.set_state(&pane, shprd_mux::AgentState::Idle);
        let seen = seen();
        // The first look has nothing to compare with: the reviewer gets the
        // benefit of the doubt.
        assert_eq!(
            probe_stuck_in(
                &mux,
                &ctx,
                scratch.home.path(),
                &env,
                ("T1", 1, "claude"),
                &seen
            ),
            StuckVerdict::Alive
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_stuck_review_whose_reviewer_is_idle_with_no_verdict_is_started_again() {
        use shprd_server::StuckVerdict;
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let (mux, env, pane) = stuck_fixture(&scratch, &ctx, true);
        mux.set_state(&pane.unwrap(), shprd_mux::AgentState::Idle);
        let seen = seen();
        let first = probe_stuck_in(
            &mux,
            &ctx,
            scratch.home.path(),
            &env,
            ("T1", 1, "claude"),
            &seen,
        );
        assert_eq!(first, StuckVerdict::Alive);
        // Same screen, still idle: it is finished without a verdict, so shprd
        // tries to start it again rather than ask anyone.
        let second = probe_stuck_in(
            &mux,
            &ctx,
            scratch.home.path(),
            &env,
            ("T1", 1, "claude"),
            &seen,
        );
        assert_ne!(second, StuckVerdict::Alive);
    }

    #[test]
    fn a_stuck_review_whose_reviewer_is_gone_is_started_again() {
        use shprd_server::StuckVerdict;
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let (mux, env, _) = stuck_fixture(&scratch, &ctx, false);
        let seen = seen();
        let verdict = probe_stuck_in(
            &mux,
            &ctx,
            scratch.home.path(),
            &env,
            ("T1", 1, "claude"),
            &seen,
        );
        assert_ne!(verdict, StuckVerdict::Alive);
    }

    #[test]
    fn a_verdict_said_while_the_review_is_merely_pending_is_collected_by_the_pass() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        pi_review_waiting(&scratch, &ctx, false);
        let mut env = pi_env(&scratch, &ctx);
        pi_record_for(&scratch, &mut env, FENCED_CLEAN);
        // The reviewer's tab is recorded, and the host no longer has it.
        request_at(&env, -3600);
        let state = ctx.state().unwrap();
        assert!(!shprd_core::review::stuck_card_open(&state, "T1"));
        let waiting = vec![("T1".to_string(), 1, "pi".to_string())];
        switch_exhausted_in(
            &FakeMux::default(),
            &ctx,
            scratch.home.path(),
            &env,
            &state,
            waiting,
            0,
        );
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        assert!(packet.join("findings.json").exists());
    }

    #[test]
    fn a_pi_reviewer_that_said_no_verdict_has_ended_and_one_with_no_record_has_not() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = pi_env(&scratch, &ctx);
        // Idle with no record at all: not started, left to the clock.
        env.spawn.transcript_roots = shprd_agents::transcript::Roots::at(scratch.home.path());
        assert!(reviewer_ended(&env, "T1", 1, "pi", false).is_none());
        // Its tab gone with no record: ended.
        assert!(matches!(
            reviewer_ended(&env, "T1", 1, "pi", true),
            Some(shprd_core::review::ReviewSwitch::Ended { .. })
        ));
        // Idle after a message that holds no findings: ended, at once.
        pi_record_for(&scratch, &mut env, "I looked at the diff; it seems fine.");
        match reviewer_ended(&env, "T1", 1, "pi", false) {
            Some(shprd_core::review::ReviewSwitch::Ended {
                task,
                attempt,
                reviewer,
                cut_off,
            }) => {
                assert_eq!((task.as_str(), attempt, reviewer.as_str()), ("T1", 1, "pi"));
                assert!(!cut_off);
            }
            other => panic!("expected an ended review, got {other:?}"),
        }
        // A last message that stops inside its findings block is cut off.
        pi_record_for(
            &scratch,
            &mut env,
            "Verdict:\n```json\n{\"findings\": [{\"sev",
        );
        assert!(matches!(
            reviewer_ended(&env, "T1", 1, "pi", false),
            Some(shprd_core::review::ReviewSwitch::Ended { cut_off: true, .. })
        ));
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        assert!(!packet.join("findings.json").exists());
    }

    #[test]
    fn a_reviewer_whose_program_cannot_read_a_record_is_refused_a_read_only_mode() {
        // pi reads its record, so its read-only mode may review.
        let scratch = Scratch::new();
        let programs = vec![Program {
            spec: shipped_spec("pi"),
            installed: true,
        }];
        let mut role = reviewer_role(Some("pi/Command Code/z-ai/glm-5.3-flash"));
        role.perm = Some(Sourced::new("read-only".to_string(), Source::You));
        let chosen = choose_reviewer(&role, "claude", Some("claude-opus-5-5"), &programs, true)
            .expect("pi reviews");
        assert_eq!(chosen.perm.as_deref(), Some("read-only"));
        let _ = scratch;
        // A program with no session reader never keeps one.
        let mut blind = shipped_spec("pi");
        blind.transcript.format = None;
        let programs = vec![Program {
            spec: blind,
            installed: true,
        }];
        let chosen = choose_reviewer(&role, "claude", Some("claude-opus-5-5"), &programs, true)
            .expect("pi still reviews");
        assert_eq!(chosen.perm, None, "its read-only mode cannot hand in");
        // The card says which mode was passed over and why.
        let note = chosen.card_note.expect("a card note");
        assert!(
            note.contains("passed over") && note.contains("read-only"),
            "{note}"
        );
    }

    /// Loads a session recorded from a live OpenCode or Kilo reviewer (SHP-122,
    /// `tests/fixtures/review-records`) into `<data home>/<program>/<program>.db`,
    /// the database the program's `[transcript]` names, with the packet folder
    /// as the session's directory. `last_text` replaces the words of the last
    /// text part (an adapted record); `fresh` stamps the last row as written now.
    fn recorded_db_session(
        scratch: &Scratch,
        env: &mut ReviewEnv<'_>,
        program: &str,
        fixture: &str,
        last_text: Option<&str>,
        fresh: bool,
    ) {
        use shprd_agents::transcript::Roots;
        env.spawn.transcript_roots = Roots::at(scratch.home.path());
        let packet = real_dir(&packet_dir(&env.reviews_dir, "t1", "T1", 1));
        std::fs::create_dir_all(&packet).unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/review-records")
            .join(fixture);
        let recorded: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let mut rows = recorded["rows"].as_array().unwrap().clone();
        if let Some(text) = last_text {
            let last = rows
                .iter_mut()
                .rev()
                .find(|row| row["table"] == "part" && row["data"]["type"] == "text")
                .unwrap();
            last["data"]["text"] = serde_json::Value::String(text.to_string());
        }
        let now = i64::try_from(shprd_core::log::Clock::now_ms(
            &shprd_core::log::SystemClock,
        ))
        .unwrap();
        if fresh {
            rows.last_mut().unwrap()["time_updated"] = serde_json::json!(now);
        }
        let dir = scratch.home.path().join(".local/share").join(program);
        std::fs::create_dir_all(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join(format!("{program}.db"))).unwrap();
        db.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
                parent_id TEXT, slug TEXT NOT NULL, directory TEXT NOT NULL,
                title TEXT NOT NULL, version TEXT NOT NULL, time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
                session_id TEXT NOT NULL, time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL, data TEXT NOT NULL);",
        )
        .unwrap();
        let created = rows
            .iter()
            .filter_map(|row| row["time_created"].as_i64())
            .min()
            .unwrap();
        let updated = rows
            .iter()
            .filter_map(|row| row["time_updated"].as_i64())
            .max()
            .unwrap();
        let directory = packet.display().to_string();
        db.execute(
            "INSERT INTO session VALUES ('ses_fixture', 'proj', NULL, 'review', ?1, 'review', \
             '1', ?2, ?3)",
            (&directory, created, updated),
        )
        .unwrap();
        for row in &rows {
            let data = row["data"].to_string().replace("{packet}", &directory);
            let id = row["id"].as_str().unwrap();
            let times = (
                row["time_created"].as_i64().unwrap(),
                row["time_updated"].as_i64().unwrap(),
            );
            if row["table"] == "message" {
                db.execute(
                    "INSERT INTO message VALUES (?1, 'ses_fixture', ?2, ?3, ?4)",
                    (id, times.0, times.1, &data),
                )
                .unwrap();
            } else {
                db.execute(
                    "INSERT INTO part VALUES (?1, ?2, 'ses_fixture', ?3, ?4, ?5)",
                    (
                        id,
                        row["message_id"].as_str().unwrap(),
                        times.0,
                        times.1,
                        &data,
                    ),
                )
                .unwrap();
            }
        }
    }

    fn program_env<'a>(scratch: &Scratch, ctx: &'a Ctx, program: &str) -> ReviewEnv<'a> {
        scratch.review_env_with(
            ctx,
            Some(program),
            vec![Program {
                spec: shipped_spec(program),
                installed: true,
            }],
        )
    }

    /// The live finding for both programs: under the engine's launch they write
    /// `findings.json` with their own write tool. The pass leaves such a verdict
    /// alone and writes no `findings.collected` beside it.
    #[test]
    fn opencode_and_kilo_reviewers_write_findings_themselves_and_are_left_alone() {
        for (program, fixture) in [
            ("opencode", "opencode-wrote-findings.json"),
            ("kilo", "kilo-wrote-findings.json"),
        ] {
            let recorded = std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/review-records")
                    .join(fixture),
            )
            .unwrap();
            let recorded: serde_json::Value = serde_json::from_str(&recorded).unwrap();
            assert!(
                recorded["rows"].as_array().unwrap().iter().any(|row| {
                    row["data"]["tool"] == "write"
                        && row["data"]["state"]["input"]["filePath"]
                            .as_str()
                            .is_some_and(|path| path.ends_with("/findings.json"))
                }),
                "{program}: the recorded reviewer wrote findings.json itself"
            );
            let scratch = Scratch::new();
            let ctx = scratch.ctx();
            scratch.reported(&ctx);
            let mut env = program_env(&scratch, &ctx, program);
            recorded_db_session(&scratch, &mut env, program, fixture, None, false);
            let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
            let written = "[{\"severity\":\"major\",\"title\":\"own\",\"location\":\"a.rs:1\",\"detail\":\"d\"}]\n";
            std::fs::write(packet.join("findings.json"), written).unwrap();
            let state = ctx.state().unwrap();
            let out = switch_exhausted_in(
                &FakeMux::default(),
                &ctx,
                scratch.home.path(),
                &env,
                &state,
                vec![("T1".to_string(), 1, program.to_string())],
                0,
            );
            assert!(out.is_empty(), "{program}: {out:?}");
            assert_eq!(
                std::fs::read_to_string(packet.join("findings.json")).unwrap(),
                written,
                "{program}: its own verdict is kept as written"
            );
            assert!(!packet.join("findings.collected").exists(), "{program}");
        }
    }

    #[test]
    fn an_opencode_reviewer_that_only_said_its_verdict_has_it_collected() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = program_env(&scratch, &ctx, "opencode");
        // The live record ends on the verdict in a fenced json block.
        recorded_db_session(
            &scratch,
            &mut env,
            "opencode",
            "opencode-wrote-findings.json",
            None,
            false,
        );
        assert!(reviewer_ended(&env, "T1", 1, "opencode", false).is_none());
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        let findings = shprd_core::review::read_findings(&packet.join("findings.json"))
            .expect("the engine wrote findings.json from the record");
        assert_eq!(findings.len(), 2);
        assert_eq!(
            findings[0].title,
            "greet output is missing the trailing exclamation mark"
        );
        assert!(packet.join("findings.collected").exists());
    }

    #[test]
    fn a_kilo_reviewer_that_only_said_its_verdict_has_it_collected() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = program_env(&scratch, &ctx, "kilo");
        // Adapted: the live Kilo reviewer wrote the file, so its last words are
        // replaced by a verdict said in an unfenced object.
        recorded_db_session(
            &scratch,
            &mut env,
            "kilo",
            "kilo-wrote-findings.json",
            Some(
                "Review done.\n{\"findings\": [{\"severity\":\"major\",\"title\":\"said\",\"location\":\"src/lib.rs:2\",\"detail\":\"d\"}]}",
            ),
            false,
        );
        assert!(reviewer_ended(&env, "T1", 1, "kilo", false).is_none());
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        let findings = shprd_core::review::read_findings(&packet.join("findings.json")).unwrap();
        assert_eq!(findings[0].title, "said");
        assert!(packet.join("findings.collected").exists());
    }

    #[test]
    fn a_kilo_reviewer_that_ended_on_prose_with_no_file_has_ended() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = program_env(&scratch, &ctx, "kilo");
        // The live record's last words name no JSON; with no findings.json in
        // the packet the review has ended, and says so at once.
        recorded_db_session(
            &scratch,
            &mut env,
            "kilo",
            "kilo-wrote-findings.json",
            None,
            false,
        );
        assert!(matches!(
            reviewer_ended(&env, "T1", 1, "kilo", false),
            Some(shprd_core::review::ReviewSwitch::Ended { cut_off: false, .. })
        ));
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        assert!(!packet.join("findings.json").exists());
    }

    #[test]
    fn a_kilo_reviewer_its_provider_refused_has_ended() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = program_env(&scratch, &ctx, "kilo");
        // The turn ended on an error with no parts: that error is its last word.
        recorded_db_session(
            &scratch,
            &mut env,
            "kilo",
            "kilo-provider-refused.json",
            None,
            false,
        );
        assert!(matches!(
            reviewer_ended(&env, "T1", 1, "kilo", false),
            Some(shprd_core::review::ReviewSwitch::Ended { cut_off: false, .. })
        ));
    }

    /// Loads an Antigravity reviewer fixture (SHP-299): the pane it left and the
    /// findings it wrote, if any.
    fn agy_fixture(name: &str) -> (String, Option<String>) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/review-records")
            .join(name);
        let recorded: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let pane = recorded["pane"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        let findings = (!recorded["findings"].is_null())
            .then(|| serde_json::to_string(&recorded["findings"]).unwrap());
        (pane, findings)
    }

    #[test]
    fn an_antigravity_reviewer_launches_able_to_write_its_findings_and_nothing_else() {
        let spec = shipped_spec("antigravity");
        // No role mode: the program's own reviewer confinement applies. It must
        // not skip permissions, and must auto-approve the findings write.
        let args = review_confinement(&spec, None);
        assert_eq!(args, ["--mode", "accept-edits", "--sandbox"]);
        assert!(!args.iter().any(|arg| arg.contains("dangerously")));
        // A role that names the full-access mode is refused the same way.
        assert_eq!(review_confinement(&spec, Some("full")), args);
    }

    #[test]
    fn an_antigravity_reviewer_that_wrote_findings_is_left_alone() {
        let (pane, findings) = agy_fixture("agy-wrote-findings.json");
        let findings = findings.expect("the fixture holds a verdict");
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let env = program_env(&scratch, &ctx, "antigravity");
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        std::fs::create_dir_all(&packet).unwrap();
        std::fs::write(packet.join("findings.json"), &findings).unwrap();
        let read = shprd_core::review::read_findings(&packet.join("findings.json"))
            .expect("the file is in the schema the engine reads");
        assert_eq!(read.len(), 1);
        // Its pane after the write says nothing about a spent account.
        let patterns = shipped_spec("antigravity").dry_patterns;
        assert!(spent_pane(&patterns, &pane, false, 0).is_none());
        let state = ctx.state().unwrap();
        let out = switch_exhausted_in(
            &FakeMux::default(),
            &ctx,
            scratch.home.path(),
            &env,
            &state,
            vec![("T1".to_string(), 1, "antigravity".to_string())],
            0,
        );
        assert!(out.is_empty(), "{out:?}");
        assert_eq!(
            std::fs::read_to_string(packet.join("findings.json")).unwrap(),
            findings
        );
        assert!(!packet.join("findings.collected").exists());
    }

    #[test]
    fn an_antigravity_reviewer_its_provider_stopped_is_not_a_verdict() {
        let (pane, findings) = agy_fixture("agy-provider-refused.json");
        assert!(findings.is_none());
        let patterns = shipped_spec("antigravity").dry_patterns;
        let spent = spent_pane(&patterns, &pane, false, 0).expect("the pane says it is spent");
        assert!(spent.reason.starts_with("out of quota"), "{}", spent.reason);
        // Still working: its words are not read.
        assert!(spent_pane(&patterns, &pane, true, 0).is_none());
        // With no findings and no record to read, a reviewer whose tab is gone
        // has ended; one still open is left to the clock.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = program_env(&scratch, &ctx, "antigravity");
        assert!(matches!(
            reviewer_ended(&env, "T1", 1, "antigravity", true),
            Some(shprd_core::review::ReviewSwitch::Ended { cut_off: false, .. })
        ));
        assert!(reviewer_ended(&env, "T1", 1, "antigravity", false).is_none());
        assert!(
            !packet_dir(&env.reviews_dir, "t1", "T1", 1)
                .join("findings.json")
                .exists()
        );
    }

    #[test]
    fn a_database_session_still_being_written_is_not_read_yet() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = program_env(&scratch, &ctx, "opencode");
        recorded_db_session(
            &scratch,
            &mut env,
            "opencode",
            "opencode-wrote-findings.json",
            None,
            true,
        );
        // Its last row was written just now: not its final word yet, so neither
        // a verdict nor an ended review.
        assert!(reviewer_ended(&env, "T1", 1, "opencode", false).is_none());
        let packet = packet_dir(&env.reviews_dir, "t1", "T1", 1);
        assert!(!packet.join("findings.json").exists());
    }

    #[test]
    fn image_proof_goes_only_to_a_reviewer_whose_model_reads_images() {
        let proofs = vec![
            ".shprd/proof/ui.png".to_string(),
            ".shprd/proof/run.txt".to_string(),
        ];
        assert_eq!(
            withheld_images(&proofs, Some("z-ai/glm-5.3-flash"), None),
            vec![".shprd/proof/ui.png".to_string()]
        );
        assert!(withheld_images(&proofs, Some("claude-opus-5-5"), None).is_empty());
        assert!(withheld_images(&proofs, None, None).is_empty());
        // NA24: pi's own `images` column outranks the name table, both ways.
        let catalog = shprd_agents::models::Catalog {
            models: vec![
                shprd_agents::models::CatalogModel {
                    id: "z-ai/glm-5.3-flash".into(),
                    name: "glm".into(),
                    efforts: Vec::new(),
                    default_effort: None,
                    fast: false,
                    images: Some(true),
                },
                shprd_agents::models::CatalogModel {
                    id: "acme/claude-lookalike".into(),
                    name: "x".into(),
                    efforts: Vec::new(),
                    default_effort: None,
                    fast: false,
                    images: Some(false),
                },
            ],
            efforts: Vec::new(),
        };
        assert!(withheld_images(&proofs, Some("z-ai/glm-5.3-flash"), Some(&catalog)).is_empty());
        assert_eq!(
            withheld_images(&proofs, Some("acme/claude-lookalike"), Some(&catalog)),
            vec![".shprd/proof/ui.png".to_string()]
        );
        let text = withheld_section(&[".shprd/proof/ui.png".to_string()]);
        assert!(
            text.contains("cannot see") || text.contains("does not read images"),
            "{text}"
        );
    }

    #[test]
    fn a_named_image_proof_that_is_missing_is_not_withheld() {
        let dir = std::env::temp_dir().join(format!("shprd-proof-{}", std::process::id()));
        let proof = dir.join(".shprd/proof");
        std::fs::create_dir_all(&proof).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(proof.join("ui.png"), b"png").unwrap_or_else(|e| panic!("{e}"));
        let root = real_dir(&dir);
        assert!(resolve_proof(&dir, &root, ".shprd/proof/ui.png").is_some());
        assert!(resolve_proof(&dir, &root, ".shprd/proof/gone.png").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn brief_for_blindness(withheld: bool) -> String {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let task = spawn::task_of(&ctx.state().unwrap_or_else(|e| panic!("{e}")), "T1")
            .unwrap_or_else(|e| panic!("{e}"))
            .clone();
        render_review_brief(&ReviewBrief {
            task: &task,
            run: "r",
            attempt: 1,
            agent: "pi",
            model: Some("z-ai/glm-5.3-flash"),
            dir: "/p",
            degraded: false,
            images_withheld: withheld,
            prompt: None,
            copy: false,
        })
    }

    /// A blind reviewer with proof present is told it is no finding, and the
    /// card records that no reviewer saw the screenshots.
    #[test]
    fn a_blind_reviewer_is_told_present_proof_is_not_a_finding() {
        let brief = brief_for_blindness(true);
        assert!(
            brief.contains("raise no finding for screenshots"),
            "{brief}"
        );
        assert!(
            brief.contains("missing altogether is still a finding"),
            "{brief}"
        );
        let text = withheld_section(&[".shprd/proof/ui.png".to_string()]);
        assert!(text.contains("that is not a finding"), "{text}");
        assert!(text.contains("run's pull request"), "{text}");
        assert!(text.contains("`.shprd/proof/ui.png`"), "{text}");
        assert!(
            text.contains("missing altogether is still a finding"),
            "{text}"
        );
        assert!(IMAGES_WITHHELD_NOTE.contains("cannot see the screenshots"));
    }

    /// A reviewer that can see images gets no such instruction and no note.
    #[test]
    fn a_reviewer_that_sees_images_gets_no_blindness_text() {
        assert!(!brief_for_blindness(false).contains("cannot read images"));
        assert_eq!(withheld_section(&[]), "");
        let proofs = vec![".shprd/proof/ui.png".to_string()];
        assert!(withheld_images(&proofs, Some("claude-opus-5-5"), None).is_empty());
    }

    /// Proof missing altogether: nothing is withheld, and the contract names
    /// the proof as not copied so the reviewer can raise it.
    #[test]
    fn missing_proof_is_named_in_the_contract_for_any_reviewer() {
        let copies = vec![(".shprd/proof/gone.png".to_string(), None)];
        let text = proof_section(&copies);
        assert!(
            text.contains("could not be copied into the packet"),
            "{text}"
        );
        assert!(text.contains("it is missing"), "{text}");
        let proofs: Vec<String> = Vec::new();
        assert!(withheld_images(&proofs, Some("z-ai/glm-5.3-flash"), None).is_empty());
    }

    /// NA6: Claude's own limit wording matches no pane phrase; the record's cut
    /// says the reviewer is spent, with the reset it printed.
    #[test]
    fn a_claude_five_hour_limit_in_the_record_is_spent() {
        use shprd_watch::records::{Cut, ErrorKind};
        let cut = Cut {
            id: String::from("u1"),
            kind: ErrorKind::Quota,
            message: String::from(
                "You've hit your 5-hour limit \u{b7} resets 1:30am (Asia/Saigon)",
            ),
            at_ms: 1_000,
            resets_at_ms: Some(10_000),
            tries: 1,
        };
        let spent = spent_record(&cut, false, 2_000).expect("spent");
        assert!(spent.reason.starts_with("out of quota"));
        assert_eq!(spent.reset_at_ms, Some(10_000));
        assert!(
            spent_record(&cut, true, 2_000).is_none(),
            "working is not read"
        );
        assert!(
            spent_record(&cut, false, 20_000).is_none(),
            "a reset that has passed is stale"
        );
    }
}
