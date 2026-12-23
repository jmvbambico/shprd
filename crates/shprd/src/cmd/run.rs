//! `shprd run …`: the run's lifecycle verbs.
//!
//! `run start` records the run's first event; `run finish` records its last,
//! closing the tabs the run opened on the way. Both are the only verbs that
//! open and close a run: `up`, the launcher that used to do it from the
//! workspace, is gone, and the service calls these instead.

use std::path::Path;

use anyhow::anyhow;
use shprd_core::event::{Event, EventKind, ResourceAction, ResourceKind, TaskId};
use shprd_core::rules::{abandonable_tasks, unfinished_tasks, unlanded};
use shprd_core::state::RunState;
use shprd_git::git::Git;
use shprd_mux::{Host, PaneId};

use crate::cli::{EndKeepingArgs, EndRunArgs, RunStartArgs};
use crate::cmd::{confirm, emit, spawn};
use crate::ctx::{CliError, Ctx};

/// Records the run's first event, and makes the branch it integrates on.
///
/// A run whose integration branch does not exist cannot move: every start cuts
/// its worktree from that branch, so the first pass fails — every pass — and
/// nothing says why. So the branch is made here, from `--base`, and recorded in
/// the resource ledger like every other branch shprd creates. A base branch
/// that does not exist either is the person's mistake, and is refused (exit 2)
/// before anything is written.
///
/// A directory that is not a git repository is left alone: a run there is a
/// log-only run, which is what the record-only paths and the tests use.
pub fn start(ctx: &Ctx, args: &RunStartArgs) -> Result<(), CliError> {
    offer_archive_of_finished_log(ctx, args.yes)?;
    refuse_a_run_in_flight(ctx)?;
    let repo = ctx.root.to_string_lossy().to_string();
    let kind = EventKind::RunStarted {
        run_id: args.run_id.clone(),
        repo,
        base_branch: args.base.clone(),
        integration_branch: args.integration.clone(),
    };
    // A refused start must leave nothing behind, so the run's own rule is asked
    // before the branch is made.
    ctx.check(&kind)?;
    refuse_a_held_branch(&ctx.root, &args.run_id, &args.integration)?;
    let cut_from = args.from.as_deref().unwrap_or(&args.base);
    let made = ensure_branch(&ctx.root, cut_from, &args.integration)?;
    let event = ctx.commit(kind)?;
    if let Err(err) = record_baselines(ctx, &args.base) {
        eprintln!("warning: no gate baseline recorded: {err:#}");
    }
    if made {
        ctx.commit(EventKind::Resource {
            action: ResourceAction::Created,
            kind: ResourceKind::Branch,
            name: args.integration.clone(),
            task: None,
        })?;
    }
    emit(ctx, &event)?;
    if !ctx.json
        && let Some(line) = int_worktree_line(ctx, &args.run_id, &args.integration)
    {
        println!("{line}");
    }
    Ok(())
}

/// Where shprd lands this run's work, said once at the start: its own worktree,
/// which holds the integration branch only while a landing is in progress.
fn int_worktree_line(ctx: &Ctx, run: &str, integration: &str) -> Option<String> {
    let home = ctx.home.as_deref()?;
    let layout = shprd_git::worktree::Layout::from_settings(home, &ctx.root);
    let repo_name = ctx.root.file_name()?.to_string_lossy().into_owned();
    let path = layout.path(&repo_name, run, "_int");
    Some(format!(
        "work lands in its own worktree at {}; it holds {integration:?} only while a task is \
         landing, so you can `git switch {integration}` in your checkout between lands",
        path.display()
    ))
}

/// Where a finished run's log is kept: `<root>/.shprd/runs/<run-id>.jsonl`.
fn archive_path(ctx: &Ctx, run_id: &str) -> Result<std::path::PathBuf, CliError> {
    let plain = !run_id.is_empty()
        && run_id != "."
        && run_id != ".."
        && !run_id.contains(['/', '\\', '\0']);
    if !plain {
        return Err(CliError::Invalid(anyhow!(
            "cannot archive run {run_id:?}: its id is not a plain file name"
        )));
    }
    Ok(ctx
        .root
        .join(".shprd")
        .join("runs")
        .join(format!("{run_id}.jsonl")))
}

/// Refuses, before anything is written, when the finished run's archive name is
/// taken, so a close never ends a run it then cannot archive.
fn check_archive_free(ctx: &Ctx, run_id: &str) -> Result<(), CliError> {
    let dest = archive_path(ctx, run_id)?;
    if dest.exists() {
        return Err(CliError::Invalid(anyhow!(
            "refusing to archive run {run_id}: {} already exists\nmove or rename it, then try again",
            dest.display()
        )));
    }
    Ok(())
}

/// Moves the finished log to `.shprd/runs/<run-id>.jsonl`, atomically.
///
/// The log is hard-linked to its new name (which fails if the name exists, so
/// nothing is overwritten) and the old name removed: at every instant the log
/// is whole under one name or both.
pub fn archive_log(ctx: &Ctx, run_id: &str) -> Result<std::path::PathBuf, CliError> {
    let dest = archive_path(ctx, run_id)?;
    let dir = dest
        .parent()
        .ok_or_else(|| CliError::other(anyhow!("archive path has no parent")))?;
    std::fs::create_dir_all(dir)
        .map_err(|err| CliError::other(anyhow!(err).context("making .shprd/runs")))?;
    std::fs::hard_link(&ctx.log_path, &dest).map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            CliError::Invalid(anyhow!(
                "refusing to archive run {run_id}: {} already exists",
                dest.display()
            ))
        } else {
            CliError::other(anyhow!(err).context("archiving the run's log"))
        }
    })?;
    std::fs::remove_file(&ctx.log_path)
        .map_err(|err| CliError::other(anyhow!(err).context("removing the archived log")))?;
    archive_asks(ctx, run_id);
    Ok(dest)
}

/// Moves the finished run's ask files (`.shprd/asks`) to `.shprd/runs/<run-id>.asks`.
///
/// A later run that reuses a task or ask id must not meet the old run's answer
/// files (NS11), and the per-pass reconcile must not keep reading them (NS29).
/// Best effort: the log is already archived, and a leftover folder is harmless
/// now that the reconcile also ignores an answer older than its ask.
fn archive_asks(ctx: &Ctx, run_id: &str) {
    let repo = ctx.root.as_path();
    let asks = shprd_core::ask::AskQueue::for_repo(repo);
    let from = asks.root();
    if !from.is_dir() {
        return;
    }
    let to = repo
        .join(".shprd")
        .join("runs")
        .join(format!("{run_id}.asks"));
    if to.exists() {
        return;
    }
    if let Err(err) = std::fs::rename(from, &to) {
        eprintln!(
            "could not archive the run's asks to {}: {err}",
            to.display()
        );
    }
}

/// A start on a finished log offers to archive it, so the person types no `mv`.
fn offer_archive_of_finished_log(ctx: &Ctx, yes: bool) -> Result<(), CliError> {
    let state = ctx.state()?;
    let (true, Some(run)) = (state.finished, &state.run) else {
        return Ok(());
    };
    let run_id = run.run_id.clone();
    check_archive_free(ctx, &run_id)?;
    let dest = archive_path(ctx, &run_id)?;
    let question = format!(
        "run {run_id} has already finished in this repository's log: archive it to {} and \
         start the new run? [y/N] ",
        dest.display()
    );
    if !confirm::answered(yes, "shprd run start", &question)? {
        return Ok(());
    }
    let dest = archive_log(ctx, &run_id)?;
    println!("archived run {run_id} to {}", dest.display());
    Ok(())
}

/// Refuses to start while this log's run has not ended, naming it and the verbs
/// that end it.
///
/// The rule that backs this ([`shprd_core::rules::RuleError::RunAlreadyStarted`])
/// only says "the run has already started": the person needs to know which run
/// and how to close it.
fn refuse_a_run_in_flight(ctx: &Ctx) -> Result<(), CliError> {
    let state = ctx.state()?;
    let Some(run) = &state.run else {
        return Ok(());
    };
    let advice = if state.finished {
        format!(
            "run {} has already finished in this repository's log, which holds one run",
            run.run_id
        )
    } else {
        format!(
            "run {} is still running (base {:?}, integration {:?}); end it with `shprd run \
             close` once its tasks have landed or been dropped, or `shprd run finish \
             --abandon` to throw its work away",
            run.run_id, run.base_branch, run.integration_branch
        )
    };
    Err(CliError::Invalid(anyhow!(
        "refusing to start run: the run has already started: {advice}"
    )))
}

/// Refuses an integration branch that another worktree has checked out.
///
/// Git allows one checkout per branch, and shprd lands in a worktree of its
/// own, so a branch the person's checkout holds makes every landing fail. The
/// refusal says where it is held and offers a branch of the run's own.
fn refuse_a_held_branch(repo: &Path, run: &str, branch: &str) -> Result<(), CliError> {
    let git = Git::new(repo);
    let Some(held) = shprd_git::worktree::checked_out_at(&git, branch) else {
        return Ok(());
    };
    Err(CliError::Invalid(anyhow!(
        "refusing to start run: branch {branch:?} is checked out at {}, and git allows a branch \
         in one worktree at a time, so shprd could not land work on it\nswitch that checkout to \
         another branch (`git -C {} switch -`), or start the run with `--integration \
         shprd/{run}/int`, a branch shprd makes for this run",
        held.display(),
        held.display()
    )))
}

/// One `git -C root <args> [path] [rev]` that is stopped after two minutes, so a
/// hung git cannot stop `run start` for ever (NS31).
fn git_quick(
    root: &Path,
    args: &[&str],
    path: Option<&Path>,
    rev: Option<&str>,
) -> std::io::Result<std::process::Output> {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(root).args(args);
    if let Some(path) = path {
        command.arg(path);
    }
    if let Some(rev) = rev {
        command.arg(rev);
    }
    shprd_core::spawn::output_timeout(&mut command, std::time::Duration::from_secs(120))
}

/// Seconds a baseline step may take: the same bound `shprd gate` gives a step.
const BASELINE_STEP_SECS: u64 = 1800;

/// Runs each worker gate on a clean checkout of the base and records how it
/// fared as a `GateBaselined` event, so a hand-in is judged against it and only
/// a regression refuses.
///
/// The gates run in a detached temporary worktree at the base's commit, never
/// in the live checkout, so the fingerprint is the base's. Best effort for
/// absent inputs: a repository with no configured worker gates, no git checkout
/// or no readable config has no baseline, and then no gate failure is excused.
/// A baseline that was run but could not be recorded is an error.
///
/// Callers: `run start` and `sync` (when the base moved).
pub fn record_baselines(ctx: &Ctx, base: &str) -> Result<usize, anyhow::Error> {
    let root = ctx.root.as_path();
    let repo = root.join(".shprd").join("config.toml");
    let Ok(config) = shprd_core::config::load(None, Some(&repo)) else {
        return Ok(0);
    };
    let commands = config.gates.worker;
    if commands.is_empty() {
        return Ok(0);
    }
    let git = Git::new(root);
    let Ok(sha) = git.rev_parse(base) else {
        return Ok(0);
    };
    let checkout = root
        .join(".shprd")
        .join(format!("baseline-checkout-{}", std::process::id()));
    if checkout.exists() {
        let _ = git_quick(
            root,
            &["worktree", "remove", "--force"],
            Some(&checkout),
            None,
        );
        let _ = std::fs::remove_dir_all(&checkout);
    }
    let added = git_quick(
        root,
        &["worktree", "add", "--detach"],
        Some(&checkout),
        Some(&sha),
    )?;
    if !added.status.success() {
        let _ = std::fs::remove_dir_all(&checkout);
        return Err(anyhow!(
            "checking out the base {sha} for its gate baseline: {}",
            String::from_utf8_lossy(&added.stderr).trim()
        ));
    }
    let ran = shprd_git::gate::run_baseline(
        &checkout,
        &commands,
        &sha,
        std::time::Duration::from_secs(BASELINE_STEP_SECS),
        &[],
    );
    let _ = git_quick(
        root,
        &["worktree", "remove", "--force"],
        Some(&checkout),
        None,
    );
    let count = ran.len();
    ctx.commit(EventKind::GateBaselined {
        base_sha: sha,
        entries: ran,
    })
    .map_err(|err| anyhow!("recording the gate baseline: {err:?}"))?;
    Ok(count)
}

/// Makes sure `branch` exists, cutting it from `base` when it does not.
///
/// Answers whether it had to create it, so the caller can record that in the
/// ledger exactly once. Every way it can fail is a refusal rather than a plain
/// error: a person who names a branch that is not there has to be told which
/// one, and the run must not start half made.
fn ensure_branch(repo: &Path, base: &str, branch: &str) -> Result<bool, CliError> {
    let git = crate::ctx::push_git(repo, repo, None);
    // Not a repository at all: a log-only run, with nothing to cut from.
    if git.run(&["rev-parse", "--git-dir"]).is_err() {
        return Ok(false);
    }
    if git.branch_exists(branch).unwrap_or(false) {
        return Ok(false);
    }
    let remote = shprd_git::worktree::remote_of(&git);
    // With a remote, its base is the truth: a stale local ref must never be the
    // point a run's tasks are cut from.
    let remote_tip = match remote.as_deref() {
        Some(name) => fetch_remote_base(&git, name, base).map_err(|err| {
            CliError::Invalid(anyhow!(
                "refusing to start run: could not fetch {base:?} from {name}: {err}\nthe \
                 integration branch is never cut from a local {base:?} that may be stale; fix \
                 the remote and start again"
            ))
        })?,
        None => None,
    };
    let local_tip = git.rev_parse(base).ok();
    let start = match (&remote_tip, &local_tip) {
        (Some(tip), local) => {
            warn_if_behind(&git, base, local.as_deref(), tip);
            tip.clone()
        }
        (None, _) if remote.is_some() => {
            return Err(CliError::Invalid(anyhow!(
                "refusing to start run: {} has no branch {base:?}, so {branch:?} cannot be cut \
                 from it (a local {base:?} may be stale and is never used when a remote is \
                 configured)\nname a base that exists on the remote with --base, or push \
                 {base:?} first",
                remote.as_deref().unwrap_or("the remote")
            )));
        }
        (None, Some(local)) => local.clone(),
        (None, None) => {
            return Err(CliError::Invalid(anyhow!(
                "refusing to start run: branch {base:?} does not exist in {}, so {branch:?} \
                 cannot be cut from it\nname an existing base with --base, or make {base:?} \
                 first (`git branch {base}`)",
                repo.display()
            )));
        }
    };
    // A different branch of that name on the remote is the person's: refuse
    // before anything is made, rather than push over it or cut a rival.
    if let Some(name) = remote.as_deref()
        && let Some(theirs) = remote_branch_tip(&git, name, branch)
        && theirs != start
    {
        return Err(CliError::Invalid(anyhow!(
            "refusing to start run: {name} already has a branch {branch:?} at {theirs}, which is \
             not the tip of {base:?} ({start}); shprd never overwrites it\nuse a different \
             --integration name, or delete or rename that remote branch"
        )));
    }
    git.run(&["branch", branch, &start]).map_err(|err| {
        CliError::Invalid(anyhow!(
            "refusing to start run: could not create the integration branch {branch:?} from \
             {base:?}: {err}"
        ))
    })?;
    if let Some(name) = remote.as_deref()
        && remote_branch_tip(&git, name, branch).is_none()
    {
        // A new branch only: a plain push, never forced.
        let spec = format!("refs/heads/{branch}:refs/heads/{branch}");
        if let Err(err) = git.run(&["push", name, &spec]) {
            let _ = git.run(&["branch", "-D", branch]);
            return Err(CliError::Invalid(anyhow!(
                "refusing to start run: could not push the new integration branch {branch:?} to \
                 {name}: {err}\nthe branch was not kept; fix the remote and start again"
            )));
        }
    }
    Ok(true)
}

/// Fetches `base` from `remote` and answers its tip.
///
/// `Ok(None)` means the remote was reached and has no such branch (then the
/// local base is all there is). A remote that cannot be reached or fetched from
/// is an `Err`: the local base may be stale, so it must not be used.
fn fetch_remote_base(git: &Git, remote: &str, base: &str) -> Result<Option<String>, String> {
    let heads = git
        .run(&[
            "ls-remote",
            "--heads",
            remote,
            &format!("refs/heads/{base}"),
        ])
        .map_err(|err| err.to_string())?;
    if heads.trim().is_empty() {
        return Ok(None);
    }
    let tracking = format!("refs/remotes/{remote}/{base}");
    let spec = format!("+refs/heads/{base}:{tracking}");
    git.run(&["fetch", remote, &spec])
        .map_err(|err| err.to_string())?;
    git.rev_parse(&tracking)
        .map(Some)
        .map_err(|err| err.to_string())
}

/// The tip of `branch` on `remote`, or `None` when the remote has none.
fn remote_branch_tip(git: &Git, remote: &str, branch: &str) -> Option<String> {
    let out = git
        .run(&[
            "ls-remote",
            "--heads",
            remote,
            &format!("refs/heads/{branch}"),
        ])
        .ok()?;
    out.split_whitespace().next().map(str::to_string)
}

/// Warns when the local `base` is not the remote's tip, so the person knows the
/// branch was cut from the remote's, not from theirs.
fn warn_if_behind(git: &Git, base: &str, local: Option<&str>, remote_tip: &str) {
    let Some(local) = local else {
        return;
    };
    if local == remote_tip {
        return;
    }
    let behind = git
        .run(&["rev-list", "--count", &format!("{local}..{remote_tip}")])
        .unwrap_or_default();
    eprintln!(
        "warning: local {base:?} is behind the remote by {} commit(s); the integration branch is \
         cut from the remote's {base:?}, not the local one (update it with `git fetch` and a \
         fast-forward of {base:?})",
        behind.trim()
    );
}

/// Records that the run is over, closing the tabs it left open.
///
/// A run with unfinished work is a human's decision, and `--abandon` is how
/// they make it. That abandon asks a human at a terminal, and asks before
/// anything is written. The event is then checked before the first close and
/// committed after the last, so the tabs and panes the host keeps are
/// collected, reported and escalated while the ledger still accepts an
/// escalation.
pub fn finish(mux: &dyn Host, ctx: &Ctx, home: Option<&Path>, end: EndRun) -> Result<(), CliError> {
    // `run close` asks the forge first: a pull request merged outside shprd is
    // recorded as merged, so the run is not refused for work that landed.
    if end.reconcile {
        crate::cmd::land::reconcile_merged(ctx, home)?;
    }
    let state = ctx.state()?;
    let archive = end.archive;
    let kind = end_kind(&state, end)?;
    ctx.check(&kind)?;
    // A close that cannot archive must not end the run first.
    let archive_as = if archive {
        let id = run_id(&state).to_string();
        check_archive_free(ctx, &id)?;
        Some(id)
    } else {
        None
    };
    let watch = watch_pane(ctx);
    spawn::close_at_run_end(mux, ctx, home, watch.as_ref());
    let event = ctx.commit(kind)?;
    print_abandoned(&state, &event);
    emit(ctx, &event)?;
    // The run is over: what its tasks shared to build goes, closed or abandoned.
    crate::cmd::janitor::remove_run_build_cache(ctx, home, &state);
    if let Some(id) = archive_as {
        let dest = archive_log(ctx, &id)?;
        if !ctx.json {
            println!("archived run {id} to {}", dest.display());
        }
        // The run is over: what of it landed goes, local and on origin.
        crate::cmd::janitor::sweep_closed_run(ctx, home, &state);
    }
    Ok(())
}

/// `shprd run finish` against the host the human is working in.
pub fn finish_verb(ctx: &Ctx, args: &EndRunArgs, home: Option<&Path>) -> Result<(), CliError> {
    finish(
        &spawn::real_mux(),
        ctx,
        home,
        EndRun::finish(args.abandon, args.yes).acting_as(confirm::named_actor()),
    )
}

/// `shprd run close`: ends a run whose work is done, and abandons nothing.
///
/// Every task has to be landed or dropped, and the work has to have somewhere to
/// be: a run whose base and integration branch are one branch has no pull
/// request to wait for. Anything else is refused with the tasks named, and the
/// refusal points at `run finish --abandon` for throwing work away.
pub fn close_verb(ctx: &Ctx, home: Option<&Path>) -> Result<(), CliError> {
    let before = ctx.state()?;
    finish(
        &spawn::real_mux(),
        ctx,
        home,
        EndRun::finish(false, false)
            .archiving()
            .reconciling()
            .acting_as(confirm::named_actor()),
    )?;
    if !ctx.json
        && let Some(why) = shprd_core::rules::safe_close_note(&before)
    {
        println!("{why}");
    }
    Ok(())
}

/// `shprd run end`: ends the run keeping the branches of what it leaves, and
/// archives its log.
///
/// It is `run finish --abandon` plus the archive `run close` does. A run with
/// nothing unfinished is a normal close. The question the terminal would ask is
/// the board's when `--confirmed` says the person already answered it there;
/// that never lets an agent end a run, because the actor check comes first.
pub fn end_verb(ctx: &Ctx, args: &EndKeepingArgs, home: Option<&Path>) -> Result<(), CliError> {
    finish(
        &spawn::real_mux(),
        ctx,
        home,
        EndRun::finish(true, false)
            .confirmed_on_board(args.confirmed)
            .archiving()
            .acting_as(confirm::named_actor()),
    )
}

/// `run pause` and `run resume`: records the person's (or, on their word, the
/// orchestrator's) pause of the engine, or its end.
///
/// The rules refuse a pause of a paused run and a resume of one that is not, so
/// a repeat says so instead of writing an event that changes nothing.
pub fn pause_verb(ctx: &Ctx, pause: bool) -> Result<(), CliError> {
    let event = ctx.commit(if pause {
        EventKind::RunPaused
    } else {
        EventKind::RunResumed
    })?;
    emit(ctx, &event)?;
    if !ctx.json {
        println!(
            "{}",
            if pause {
                "paused: no new task starts and nothing lands until `shprd run resume`; \
                 running workers and reviews carry on"
            } else {
                "resumed: tasks start and land again"
            }
        );
    }
    Ok(())
}

/// The event that ends the run, or the refusal that says why it cannot.
///
/// A run is over only when every task reached a terminal state and the work
/// that landed is merged: the pull request the run opened has to have merged,
/// or the work sits on a branch nothing will pick up. Anything else is work a
/// human would lose, so it is refused with the tasks named one per line.
/// `abandon` is the explicit choice to end it anyway: the event then carries
/// the tasks that were left, which is what the log keeps for the human.
fn finish_kind(state: &RunState, abandon: bool) -> Result<EventKind, CliError> {
    let unfinished = unfinished_tasks(state);
    // What an abandon names: the unfinished work, plus the integrated work
    // while the pull request that would carry it has not merged. An abandon
    // with nothing to abandon is a normal finish, and goes through the checks
    // that carry no list.
    let abandoned = abandonable_tasks(state);
    if abandon && !abandoned.is_empty() {
        return Ok(EventKind::RunFinished { abandoned });
    }
    if !unfinished.is_empty() {
        return Err(CliError::Invalid(anyhow!(
            "refusing to end run {}\n{}\n{}",
            run_id(state),
            unfinished_lines(state, &unfinished),
            RESTART_ADVICE
        )));
    }
    if unlanded(state) {
        return Err(CliError::Invalid(anyhow!(
            "refusing to end run {}: every task is integrated, but the run's pull \
             request has not merged, so nothing carries the work yet\nrun `shprd \
             land` to open it and `shprd land --merge` to merge it, or\n{}",
            run_id(state),
            RESTART_ADVICE
        )));
    }
    Ok(EventKind::RunFinished {
        abandoned: Vec::new(),
    })
}

/// The event that ends the run, once a human has answered for an abandon.
///
/// [`finish_kind`] decides what the event is, and an abandon that leaves work
/// behind is the human's, so it is asked at a terminal before anything is
/// recorded.
fn end_kind(state: &RunState, end: EndRun) -> Result<EventKind, CliError> {
    let kind = finish_kind(state, end.abandon)?;
    let EventKind::RunFinished { abandoned } = &kind else {
        return Ok(kind);
    };
    // A finish with nothing to abandon is a normal finish: there is no work to
    // throw away, so there is nothing to ask.
    if abandoned.is_empty() {
        return Ok(kind);
    }
    confirm::require_human(
        &end.actor,
        "abandons a run",
        "abandoning work is a button on the board (End keeping branches, or Close run); say so in one line, or when the work is all landed or dropped raise a Confirm card with `shprd agent propose close <task> --reason \"<why>\"`",
    )?;
    let question = abandon_question(state, abandoned);
    let answer = if end.confirmed {
        true
    } else {
        confirm::answered(end.yes, end.verb, &question)?
    };
    decided(state, abandoned, answer)?;
    Ok(kind)
}

/// The question an abandon asks, naming the run and everything it would leave.
///
/// Each task carries its status and its branch: the branch is the handle on the
/// work once the run is over, and the thing the human is agreeing to keep.
fn abandon_question(state: &RunState, abandoned: &[TaskId]) -> String {
    format!(
        "abandon run {} and leave: {}? their branches are kept [y/N] ",
        run_id(state),
        left_list(state, abandoned)
    )
}

/// One phrase per task being left: its status, and the branch that keeps it.
fn left_list(state: &RunState, abandoned: &[TaskId]) -> String {
    abandoned
        .iter()
        .map(|id| {
            let status = state
                .tasks
                .get(id)
                .map_or("unknown", |task| crate::summary::status_name(task.status));
            match task_branch(state, id) {
                Some(branch) => format!("{id} ({status}, branch {branch})"),
                None => format!("{id} ({status}, no branch: it never started)"),
            }
        })
        .collect::<Vec<String>>()
        .join(", ")
}

/// What a 'no' to the abandon question means: the run stays exactly as it was.
///
/// The event is never written, so nothing is logged, no tab is closed and the
/// branches stay put. A 'yes' hands the caller the event it already has.
fn decided(state: &RunState, abandoned: &[TaskId], answer: bool) -> Result<(), CliError> {
    if answer {
        return Ok(());
    }
    Err(CliError::Invalid(anyhow!(
        "not abandoned: run {} is still in flight, so nothing was logged and no tab was \
         closed\nkept: {}\nthe run is as it was: ending it anyway is the run strip's \
         button on the board, when the person means it",
        run_id(state),
        left_list(state, abandoned)
    )))
}

/// How the verb that ends a run was asked to end it.
///
/// The flags travel together with the command a refusal names, so a message
/// never points at a verb the caller did not run.
#[derive(Debug, Clone)]
pub(crate) struct EndRun {
    /// End the run even though tasks are unfinished, keeping their branches.
    pub abandon: bool,
    /// Answer the abandon's question for the record: a debug build only.
    pub yes: bool,
    /// The person answered the abandon's question on the board, naming what it
    /// leaves: there is no terminal to ask. The actor check still runs first.
    pub confirmed: bool,
    /// The command a refusal names, e.g. `shprd run finish --abandon`.
    pub verb: &'static str,
    /// Move the finished log to `.shprd/runs/<run-id>.jsonl` once it is closed.
    pub archive: bool,
    /// Ask the forge whether the run's pull request merged before deciding.
    reconcile: bool,
    /// The actor the environment named, read at the verb's boundary.
    ///
    /// Empty is "nothing was named", which is a human. The constructors leave
    /// it empty, so the tests that end a run are not at the mercy of the
    /// `SHPRD_ACTOR` the test process inherited; a test that needs a named
    /// actor injects one with [`EndRun::acting_as`].
    actor: String,
}

impl EndRun {
    /// `shprd run finish` as the human typed it.
    pub const fn finish(abandon: bool, yes: bool) -> Self {
        Self {
            abandon,
            yes,
            confirmed: false,
            verb: FINISH_VERB,
            archive: false,
            reconcile: false,
            actor: String::new(),
        }
    }

    /// Also move the finished log to `.shprd/runs/<run-id>.jsonl`.
    #[must_use]
    pub const fn archiving(mut self) -> Self {
        self.archive = true;
        self
    }

    /// Skip the terminal question: the board already took the person's answer.
    #[must_use]
    pub const fn confirmed_on_board(mut self, confirmed: bool) -> Self {
        self.confirmed = confirmed;
        self
    }

    /// Look for a merge the forge made without shprd before deciding.
    #[must_use]
    pub const fn reconciling(mut self) -> Self {
        self.reconcile = true;
        self
    }

    /// The actor the environment named, for the abandon's human check.
    #[must_use]
    pub fn acting_as(mut self, named: impl Into<String>) -> Self {
        self.actor = named.into();
        self
    }

    /// A plain finish: it abandons nothing, so it asks nothing.
    ///
    /// The verb itself always carries the flags a human typed, so this exists
    /// for the tests that end a run without abandoning anything.
    #[cfg(test)]
    pub const fn plain() -> Self {
        Self::finish(false, false)
    }
}

/// The command that abandons through `shprd run finish`.
const FINISH_VERB: &str = "shprd run finish --abandon";

/// What a human can do instead of ending a run with work still in it.
///
/// The escape hatch says what it keeps: the branches their work sits on.
const RESTART_ADVICE: &str = "finish or drop the unfinished tasks (`shprd agent propose drop \
     <task> --reason \"<why>\"` raises a Confirm card on the board), or tell the person in one \
     line that ending the run anyway, keeping the branches, is the run strip's button on the board";

/// One line per unfinished task, naming the task and where it sits.
fn unfinished_lines(state: &RunState, unfinished: &[TaskId]) -> String {
    let lines: Vec<String> = unfinished
        .iter()
        .map(|id| {
            let status = state
                .tasks
                .get(id)
                .map_or("unknown", |task| crate::summary::status_name(task.status));
            format!("  {id}  {status}")
        })
        .collect();
    format!(
        "{} task(s) unfinished:\n{}",
        unfinished.len(),
        lines.join("\n")
    )
}

/// The run's identifier, for a message about it.
fn run_id(state: &RunState) -> &str {
    state.run.as_ref().map_or("?", |run| run.run_id.as_str())
}

/// Tells a human which branches keep the work an abandoned run left behind.
///
/// Nothing is printed for a run that abandoned nothing: a run that ended with
/// its work integrated and merged has no loose ends to name.
fn print_abandoned(state: &RunState, event: &Event) {
    let EventKind::RunFinished { abandoned } = &event.kind else {
        return;
    };
    for line in abandoned_lines(state, abandoned) {
        println!("{line}");
    }
}

/// The lines a human reads when a run is abandoned: what was left, and where.
///
/// The branch is the point: the run is over and its log is about to be
/// archived, so the branch name is the only handle on the work that survived.
fn abandoned_lines(state: &RunState, abandoned: &[TaskId]) -> Vec<String> {
    if abandoned.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!(
        "ended the run with unfinished tasks: {}",
        abandoned.join(", ")
    )];
    for id in abandoned {
        let status = state
            .tasks
            .get(id)
            .map_or("unknown", |task| crate::summary::status_name(task.status));
        lines.push(match task_branch(state, id) {
            Some(branch) => format!("  {id}  {status}  branch {branch}"),
            None => format!("  {id}  {status}  no branch: it never started"),
        });
    }
    lines
}

/// The branch a task's work sits on, as the attempt that made it recorded it.
///
/// A spawn names it from [`shprd_git::worktree::Layout::branch_name`] and the
/// log keeps it on the attempt, so this is the branch a human goes to and the
/// one the janitor would archive. A task nothing ever spawned has none: the
/// name a spawn would have made names nothing on disk.
fn task_branch<'a>(state: &'a RunState, id: &TaskId) -> Option<&'a str> {
    state
        .tasks
        .get(id)?
        .attempts
        .last()
        .map(|attempt| attempt.branch.as_str())
}

/// The watchdog's pane, which run end closes as its last act.
///
/// The watchdog watches a run that is over, so it has nothing left to do. The
/// pane is named here and closed by [`spawn::close_at_run_end`], so a pane the
/// host keeps is listed with everything else the run left open.
fn watch_pane(ctx: &Ctx) -> Option<PaneId> {
    let watch = ctx.state().ok().and_then(|state| state.watch)?;
    Some(PaneId::new(watch.pane))
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result, anyhow};
    use shprd_core::event::{Actor, ReportStatus};
    use shprd_mux::fake::{Call, FakeMux};
    use tempfile::TempDir;

    use super::*;
    use crate::cmd::spawn::fault::{Fault, FlakyMux};

    #[test]
    fn run_start_records_the_gates_as_they_fail_on_the_base() -> Result<()> {
        let repo = TempDir::new()?;
        let git = |args: &[&str]| -> Result<()> {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()?;
            anyhow::ensure!(out.status.success(), "git {args:?}: {out:?}");
            Ok(())
        };
        git(&["init", "-q", "-b", "main"])?;
        std::fs::create_dir_all(repo.path().join(".shprd"))?;
        std::fs::write(
            repo.path().join(".shprd/config.toml"),
            "[gates]\nworker = [\"echo '62 errors'; exit 1\"]\n",
        )?;
        std::fs::write(repo.path().join("a.txt"), "a")?;
        git(&["add", "a.txt"])?;
        git(&["commit", "-q", "-m", "base"])?;
        let ctx = Ctx::new(
            repo.path().to_path_buf(),
            shprd_core::event::Actor::Human,
            false,
            true,
        );
        ctx.commit(EventKind::RunStarted {
            run_id: "rbase1".to_string(),
            repo: repo.path().display().to_string(),
            base_branch: "main".to_string(),
            integration_branch: "shprd/rbase1/int".to_string(),
        })
        .map_err(|err| anyhow!("{err:?}"))?;
        let n = record_baselines(&ctx, "main")?;
        assert_eq!(n, 1);
        let state = ctx.state().map_err(|err| anyhow::anyhow!("{err:?}"))?;
        let entry = state
            .gate_baselines
            .entries
            .first()
            .context("one baseline")?;
        assert!(!entry.passed);
        assert_eq!(entry.exit_code, Some(1));
        assert_eq!(entry.fingerprint.errors, Some(62));
        assert_eq!(entry.base_sha.len(), 40);
        Ok(())
    }

    /// The run id every fixture starts, so a tab record finds its run folder.
    const RUN: &str = "rrun1";

    /// Turns a verb's failure into an [`anyhow::Error`], which is what a test
    /// returns so a failing assertion prints the verb's own message.
    fn failed(err: CliError) -> anyhow::Error {
        anyhow!("{err}")
    }

    /// A temp home and a temp repository, with a run in flight.
    struct Fixture {
        /// Temp home: the run's briefs and tab records land here.
        home: TempDir,
        /// Temp repository, the run's root and log.
        repo: TempDir,
    }

    impl Fixture {
        /// A temp home and a temp repository, with no run in the log yet.
        fn new() -> Result<Self> {
            Ok(Self {
                home: TempDir::new()?,
                repo: TempDir::new()?,
            })
        }

        /// A context with no run in its log, for a test that records its own.
        fn empty(&self) -> Ctx {
            Ctx::new(self.repo.path().to_path_buf(), Actor::Human, false, true)
        }

        /// The context `finish` takes, with a run started.
        fn ctx(&self) -> Result<Ctx> {
            let ctx = self.empty();
            ctx.commit(EventKind::RunStarted {
                run_id: RUN.to_string(),
                repo: self.repo.path().display().to_string(),
                base_branch: "main".to_string(),
                integration_branch: format!("shprd/{RUN}/int"),
            })
            .map_err(|err| anyhow!("{err}"))?;
            Ok(ctx)
        }

        /// Where the run's tab records belong: keyed on the repository, as the
        /// spawn that wrote them keys them.
        fn briefs(&self) -> std::path::PathBuf {
            shprd_git::worktree::Layout::from_settings(self.home.path(), self.repo.path())
                .briefs_dir()
                .join(RUN)
        }

        /// Writes a tab record, the way a spawn leaves one beside the brief.
        fn record(&self, name: &str, tab: &shprd_mux::TabId) -> Result<()> {
            std::fs::create_dir_all(self.briefs())?;
            std::fs::write(self.briefs().join(name), tab.as_str())?;
            Ok(())
        }
    }

    /// The log's escalations, as their task and body.
    fn escalations(ctx: &Ctx) -> Result<Vec<(Option<String>, String)>> {
        let (_, events) = ctx.load_owned().map_err(|err| anyhow!("{err}"))?;
        Ok(events
            .iter()
            .cloned()
            .filter_map(|event| match event.kind {
                EventKind::Escalated { task, body, .. } => Some((task, body)),
                _ => None,
            })
            .collect())
    }

    /// A host with one workspace, and a tab in it.
    fn a_tab(mux: &FakeMux, fixture: &Fixture) -> Result<shprd_mux::Tab> {
        let workspace = mux.find_space("ws").map_err(|err| anyhow!("{err}"))?;
        let workspace = match workspace {
            Some(workspace) => workspace,
            None => mux
                .create_space("ws", fixture.repo.path())
                .map_err(|err| anyhow!("{err}"))?,
        };
        mux.spawn(&workspace.id, "worker", &[], &[], fixture.repo.path())
            .map_err(|err| anyhow!("{err}"))
    }

    /// Starts a run with the id the end-of-run tests expect.
    fn started(ctx: &Ctx) -> Result<()> {
        // A test that started the run its own way keeps it.
        if ctx.state().map_err(failed)?.run.is_some() {
            return Ok(());
        }
        started_on(ctx, "shprd/rabc123/int")
    }

    /// Starts the run on `integration`, cut from `main`.
    fn started_on(ctx: &Ctx, integration: &str) -> Result<()> {
        ctx.commit(EventKind::RunStarted {
            run_id: "rabc123".to_string(),
            repo: "/tmp/repo".to_string(),
            base_branch: "main".to_string(),
            integration_branch: integration.to_string(),
        })
        .map_err(failed)?;
        Ok(())
    }

    /// Starts a run, then adds one task and spawns an agent for it.
    fn working_task(ctx: &Ctx) -> Result<()> {
        started(ctx)?;
        ctx.commit(EventKind::TaskAdded {
            task: "M4.1".to_string(),
            title: "the run's lifecycle".to_string(),
            scope: vec!["crates/shprd".to_string()],
            acceptance: vec!["the run ends".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        })
        .map_err(failed)?;
        ctx.commit(EventKind::Spawned {
            task: "M4.1".to_string(),
            attempt: 1,
            agent: "claude/claude-opus-5-5".to_string(),
            model: None,
            worktree: "/tmp/repo/wt".to_string(),
            branch: "feature/m4-up".to_string(),
        })
        .map_err(failed)?;
        Ok(())
    }

    /// Reports the working task's attempt completed: it waits on its gates.
    fn reported_task(ctx: &Ctx) -> Result<()> {
        working_task(ctx)?;
        ctx.commit(EventKind::Reported {
            task: "M4.1".to_string(),
            attempt: 1,
            status: ReportStatus::Completed,
            summary: "done".to_string(),
            tests: Vec::new(),
            checks: vec![shprd_core::event::CheckReport::passed(
                "tests",
                "cargo test",
            )],
            changed_paths: Vec::new(),
            commit: None,
            skills_used: Vec::new(),
            proofs: Vec::new(),
        })
        .map_err(failed)?;
        Ok(())
    }

    /// The reported task's first gate passed, so it waits to be integrated.
    fn passed_task(ctx: &Ctx) -> Result<()> {
        reported_task(ctx)?;
        let engine = Ctx {
            actor: shprd_core::event::Actor::Engine,
            ..ctx.clone()
        };
        let request = engine
            .commit(EventKind::ReviewRequested {
                task: "M4.1".to_string(),
                attempt: 1,
                reviewer: "codex/m1".to_string(),
                degraded: false,
                note: None,
                head: None,
            })
            .map_err(failed)?;
        engine
            .commit(EventKind::GatePassed {
                task: "M4.1".to_string(),
                attempt: 1,
                gate: "review".to_string(),
                findings: Vec::new(),
                source: Some(shprd_core::event::ReviewSource {
                    reviewer: "codex/m1".to_string(),
                    findings_sha256: "ba7816bf8f01cfea".to_string(),
                    request_seq: request.seq,
                }),
            })
            .map_err(failed)?;
        Ok(())
    }

    /// The passed task integrated, with the pull request carrying it merged.
    ///
    /// This is the one shape of run that ends without a human's say-so: every
    /// task landed and the pull request carrying that work merged.
    fn landed_task(ctx: &Ctx) -> Result<()> {
        passed_task(ctx)?;
        ctx.commit(EventKind::Integrated {
            task: "M4.1".to_string(),
            commits: vec!["abc1234".to_string()],
        })
        .map_err(failed)?;
        ctx.commit(EventKind::PrOpened {
            number: 7,
            url: "https://example.invalid/pr/7".to_string(),
            head: "shprd/rabc123/int".to_string(),
        })
        .map_err(failed)?;
        ctx.commit(EventKind::PrMerged {
            number: 7,
            head: "abc1234".to_string(),
        })
        .map_err(failed)?;
        Ok(())
    }

    /// What an end-of-run test needs: a run in a temp repository, and a host.
    fn end_fixture() -> Result<(Fixture, Ctx, FakeMux)> {
        let fixture = Fixture::new()?;
        let ctx = fixture.empty();
        Ok((fixture, ctx, FakeMux::default()))
    }

    #[test]
    fn finish_escalates_the_worker_tab_the_host_will_not_close() -> Result<()> {
        let fixture = Fixture::new()?;
        let ctx = fixture.ctx()?;
        let fake = FakeMux::default();
        let tab = a_tab(&fake, &fixture)?;
        fixture.record("T2-a1.tab", &tab.id)?;
        let mux = FlakyMux::new(fake, Fault::CloseTab);

        finish(&mux, &ctx, Some(fixture.home.path()), EndRun::plain()).map_err(failed)?;

        let recorded = escalations(&ctx)?;
        assert_eq!(recorded.len(), 1, "one escalation: {recorded:?}");
        let body = &recorded[0].1;
        assert!(
            body.contains("worker tab for T2"),
            "names what it is: {body}"
        );
        assert!(body.contains(tab.id.as_str()), "names its id: {body}");
        assert!(
            ctx.state().map_err(failed)?.finished,
            "the run ended anyway"
        );
        Ok(())
    }

    #[test]
    fn finish_escalates_the_watchdog_pane_the_host_will_not_close() -> Result<()> {
        let fixture = Fixture::new()?;
        let ctx = fixture.ctx()?;
        ctx.commit(EventKind::WatchLaunched {
            pane: "pane-99".to_string(),
            process_group: None,
        })
        .map_err(|err| anyhow!("{err}"))?;
        let mux = FakeMux::default().failing_close_pane("the pane is busy");

        finish(&mux, &ctx, Some(fixture.home.path()), EndRun::plain()).map_err(failed)?;

        let recorded = escalations(&ctx)?;
        assert_eq!(recorded.len(), 1, "one escalation: {recorded:?}");
        let body = &recorded[0].1;
        assert!(body.contains("watchdog pane"), "names what it is: {body}");
        assert!(body.contains("pane-99"), "names its id: {body}");
        Ok(())
    }

    #[test]
    fn finish_records_no_escalation_when_every_tab_and_pane_closes() -> Result<()> {
        let fixture = Fixture::new()?;
        let ctx = fixture.ctx()?;
        ctx.commit(EventKind::WatchLaunched {
            pane: "pane-99".to_string(),
            process_group: None,
        })
        .map_err(|err| anyhow!("{err}"))?;
        let mux = FakeMux::default();
        let tab = a_tab(&mux, &fixture)?;
        fixture.record("T2-a1.tab", &tab.id)?;

        finish(&mux, &ctx, Some(fixture.home.path()), EndRun::plain()).map_err(failed)?;

        assert!(
            escalations(&ctx)?.is_empty(),
            "nothing was left over, so there is nothing to escalate"
        );
        let closed = mux
            .calls()
            .into_iter()
            .any(|call| matches!(call, Call::CloseTab(closed) if closed == tab.id));
        assert!(closed, "the recorded tab is closed: {:?}", mux.calls());
        assert!(ctx.state().map_err(failed)?.finished, "the run ended");
        Ok(())
    }

    /// Ending a run deletes the shared build cache it made (and only its own).
    #[test]
    fn finish_removes_the_runs_shared_build_cache() -> Result<()> {
        let fixture = Fixture::new()?;
        let ctx = fixture.ctx()?;
        let layout = shprd_git::worktree::Layout::from_settings(fixture.home.path(), &ctx.root);
        let name = crate::cmd::land::repo_name(&ctx).map_err(failed)?;
        let run = ctx
            .state()
            .map_err(failed)?
            .run
            .map(|run| run.run_id)
            .ok_or_else(|| anyhow!("the fixture has no run"))?;
        for id in [run.as_str(), "another-run"] {
            let dir = shprd_git::build_cache::run_dir(&layout, &name, id).join("cargo_target_dir");
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join("out"), b"x")?;
        }

        finish(
            &FakeMux::default(),
            &ctx,
            Some(fixture.home.path()),
            EndRun::plain(),
        )
        .map_err(failed)?;

        assert!(!shprd_git::build_cache::run_dir(&layout, &name, &run).exists());
        assert!(shprd_git::build_cache::run_dir(&layout, &name, "another-run").exists());
        Ok(())
    }

    /// Run end stops every agent a task left and never closes the repository's
    /// space: it is where the coordinator lives, so it is not shprd's to close.
    #[test]
    fn finish_stops_the_tasks_agents_and_keeps_the_repositorys_space() -> Result<()> {
        let fixture = Fixture::new()?;
        let ctx = fixture.ctx()?;
        ctx.commit(EventKind::TaskAdded {
            task: "T2".to_string(),
            title: "abandoned".to_string(),
            scope: vec!["crates/shprd".to_string()],
            acceptance: vec!["it works".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        })
        .map_err(|err| anyhow!("{err}"))?;
        let mux = FakeMux::default();
        let repo_name = fixture
            .repo
            .path()
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let space = mux
            .create_space(&spawn::repo_space_name(&repo_name), fixture.repo.path())
            .map_err(|err| anyhow!("{err}"))?;
        let agent = mux
            .spawn_agent(&shprd_mux::AgentLaunch {
                space: &space.id,
                title: "worker",
                argv: &[],
                env: &[],
                cwd: fixture.repo.path(),
                role: shprd_mux::AgentRole::Worker,
                task: Some("T2"),
                program: "claude",
                parent: None,
            })
            .map_err(|err| anyhow!("{err}"))?;
        fixture.record("T2-a1.tab", &agent.id)?;

        finish(
            &mux,
            &ctx,
            Some(fixture.home.path()),
            EndRun::finish(true, true),
        )
        .map_err(failed)?;

        assert!(
            mux.list_agents()
                .map_err(|err| anyhow!("{err}"))?
                .is_empty(),
            "the task's agent was stopped"
        );
        assert!(
            !mux.calls()
                .iter()
                .any(|call| matches!(call, Call::CloseSpace(_))),
            "no space is closed: {:?}",
            mux.calls()
        );
        assert!(
            mux.find_space(&spawn::repo_space_name(&repo_name))
                .map_err(|err| anyhow!("{err}"))?
                .is_some(),
            "the coordinator's space stayed"
        );
        Ok(())
    }

    #[test]
    fn finish_counts_a_pane_and_tab_already_gone_as_closed() -> Result<()> {
        let fixture = Fixture::new()?;
        let ctx = fixture.ctx()?;
        ctx.commit(EventKind::WatchLaunched {
            pane: "pane-404".to_string(),
            process_group: None,
        })
        .map_err(|err| anyhow!("{err}"))?;
        let fake = FakeMux::default();
        let workspace = fake
            .create_space("ws", fixture.repo.path())
            .map_err(|err| anyhow!("{err}"))?;
        let tab = fake
            .spawn(&workspace.id, "worker", &[], &[], fixture.repo.path())
            .map_err(|err| anyhow!("{err}"))?;
        fixture.record("T2-a1.tab", &tab.id)?;
        fake.close_tab(&tab.id).map_err(|err| anyhow!("{err}"))?;

        finish(&fake, &ctx, Some(fixture.home.path()), EndRun::plain()).map_err(failed)?;

        assert!(
            escalations(&ctx)?.is_empty(),
            "the host already closed both, so nothing is left over"
        );
        Ok(())
    }

    #[test]
    fn a_refused_finish_closes_no_tab() -> Result<()> {
        let fixture = Fixture::new()?;
        let ctx = fixture.ctx()?;
        ctx.commit(EventKind::TaskAdded {
            task: "T1".to_string(),
            title: "working".to_string(),
            scope: vec!["crates/shprd".to_string()],
            acceptance: vec!["it works".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        })
        .map_err(|err| anyhow!("{err}"))?;
        ctx.commit(EventKind::Spawned {
            task: "T1".to_string(),
            attempt: 1,
            agent: "claude/claude-opus-5-5".to_string(),
            model: None,
            worktree: "/tmp/wt".to_string(),
            branch: "shprd/r/T1".to_string(),
        })
        .map_err(|err| anyhow!("{err}"))?;
        let mux = FakeMux::default();
        let tab = a_tab(&mux, &fixture)?;
        fixture.record("T1-a1.tab", &tab.id)?;

        let err = finish(&mux, &ctx, Some(fixture.home.path()), EndRun::plain())
            .err()
            .context("finish must refuse a working task")?;

        assert_eq!(err.exit_code(), 2, "{err}");
        assert!(
            !mux.calls()
                .iter()
                .any(|call| matches!(call, Call::CloseTab(_))),
            "a refused finish closes no tab: {:?}",
            mux.calls()
        );
        assert!(!ctx.state().map_err(failed)?.finished);
        Ok(())
    }

    #[test]
    fn finish_refuses_while_a_task_is_working() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        working_task(&ctx)?;
        let err = finish(&mux, &ctx, Some(fixture.home.path()), EndRun::plain())
            .err()
            .context("finish must refuse")?;
        assert_eq!(err.exit_code(), 2, "{err}");
        let message = err.to_string();
        assert!(message.contains("working"), "{message}");
        assert!(message.contains("agent propose drop"), "{message}");
        assert!(
            !ctx.state().map_err(failed)?.finished,
            "a refused finish writes nothing"
        );
        Ok(())
    }

    #[test]
    fn finish_refuses_a_reported_task() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        reported_task(&ctx)?;
        let before = ctx.state().map_err(failed)?.last_seq;
        let err = finish(&mux, &ctx, Some(fixture.home.path()), EndRun::plain())
            .err()
            .context("finish must refuse a reported task")?;

        assert_eq!(err.exit_code(), 2, "{err}");
        let message = err.to_string();
        assert!(message.contains("M4.1"), "{message}");
        assert!(message.contains("reported"), "{message}");
        assert!(message.contains("1 task(s) unfinished"), "{message}");
        assert!(message.contains("agent propose drop"), "{message}");
        let state = ctx.state().map_err(failed)?;
        assert!(!state.finished, "a refused finish writes nothing");
        assert_eq!(state.last_seq, before, "a refusal appends no event");
        Ok(())
    }

    #[test]
    fn finish_refuses_a_passed_task_that_was_never_integrated() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        passed_task(&ctx)?;
        let err = finish(&mux, &ctx, Some(fixture.home.path()), EndRun::plain())
            .err()
            .context("finish must refuse work that was never integrated")?;

        assert_eq!(err.exit_code(), 2, "{err}");
        assert!(err.to_string().contains("M4.1"), "{err}");
        // The word a human needs is the status the task is actually in.
        assert!(err.to_string().contains("passed"), "{err}");
        assert!(!ctx.state().map_err(failed)?.finished);
        Ok(())
    }

    #[test]
    fn finish_refuses_landed_work_whose_pull_request_has_not_merged() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        passed_task(&ctx)?;
        ctx.commit(EventKind::Integrated {
            task: "M4.1".to_string(),
            commits: vec!["abc1234".to_string()],
        })
        .map_err(failed)?;
        let err = finish(&mux, &ctx, Some(fixture.home.path()), EndRun::plain())
            .err()
            .context("finish must refuse work nothing carries")?;

        assert_eq!(err.exit_code(), 2, "{err}");
        assert!(err.to_string().contains("shprd land"), "{err}");
        assert!(err.to_string().contains("agent propose drop"), "{err}");
        assert!(!ctx.state().map_err(failed)?.finished);
        Ok(())
    }

    #[test]
    fn finish_abandon_ends_a_run_whose_pull_request_never_merged() -> Result<()> {
        // The refusal above names `--abandon` as the way out, so it has to work
        // even though nothing is unfinished: it ends the run naming the landed
        // task whose work the unmerged pull request would have carried.
        let (fixture, ctx, mux) = end_fixture()?;
        passed_task(&ctx)?;
        ctx.commit(EventKind::Integrated {
            task: "M4.1".to_string(),
            commits: vec!["abc1234".to_string()],
        })
        .map_err(failed)?;
        let before = ctx.state().map_err(failed)?;
        finish(
            &mux,
            &ctx,
            Some(fixture.home.path()),
            EndRun::finish(true, true),
        )
        .map_err(failed)?;

        let state = ctx.state().map_err(failed)?;
        assert!(state.finished, "the abandon ends the run");
        assert_eq!(
            state.abandoned,
            vec!["M4.1".to_string()],
            "the landed task is what the unmerged pull request left behind"
        );
        let lines = abandoned_lines(&before, &state.abandoned);
        assert!(
            lines.iter().any(|line| line.contains("integrated")),
            "each abandoned task is named with its status: {lines:?}"
        );
        Ok(())
    }

    #[test]
    fn finish_finishes_a_run_whose_work_landed_and_merged() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        landed_task(&ctx)?;
        finish(&mux, &ctx, Some(fixture.home.path()), EndRun::plain()).map_err(failed)?;

        let state = ctx.state().map_err(failed)?;
        assert!(state.finished);
        assert!(
            state.abandoned.is_empty(),
            "a run that landed everything abandoned nothing"
        );
        Ok(())
    }

    #[test]
    fn finish_abandon_records_the_tasks_it_left_and_their_branches() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        reported_task(&ctx)?;
        let before = ctx.state().map_err(failed)?;
        finish(
            &mux,
            &ctx,
            Some(fixture.home.path()),
            EndRun::finish(true, true),
        )
        .map_err(failed)?;

        let state = ctx.state().map_err(failed)?;
        assert!(state.finished, "abandon is the explicit way to end the run");
        assert_eq!(state.abandoned, vec!["M4.1".to_string()]);
        let lines = abandoned_lines(&before, &state.abandoned);
        assert!(
            lines.iter().any(|line| line.contains("feature/m4-up")),
            "a human is told the branch that keeps the work: {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("reported")),
            "each abandoned task is named with its status: {lines:?}"
        );
        Ok(())
    }

    #[test]
    fn finish_refuses_and_abandons_its_unfinished_work() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        reported_task(&ctx)?;
        let err = finish(&mux, &ctx, Some(fixture.home.path()), EndRun::plain())
            .err()
            .context("finish must refuse unfinished work")?;
        assert_eq!(err.exit_code(), 2, "{err}");
        assert!(!ctx.state().map_err(failed)?.finished);

        finish(
            &mux,
            &ctx,
            Some(fixture.home.path()),
            EndRun::finish(true, true),
        )
        .map_err(failed)?;
        let state = ctx.state().map_err(failed)?;
        assert!(state.finished);
        assert_eq!(state.abandoned, vec!["M4.1".to_string()]);
        Ok(())
    }

    #[test]
    fn an_abandon_refuses_an_actor_that_is_not_a_human() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        reported_task(&ctx)?;
        let before = ctx.state().map_err(failed)?;

        // The actor is injected, not inherited: the process may run with any
        // `SHPRD_ACTOR` and this still tests the refusal itself.
        let err = finish(
            &mux,
            &ctx,
            Some(fixture.home.path()),
            EndRun::finish(true, true).acting_as("engine"),
        )
        .err()
        .context("an abandon must refuse a named non-human actor")?;

        assert_eq!(err.exit_code(), 2, "{err}");
        assert!(err.to_string().contains("SHPRD_ACTOR=engine"), "{err}");
        let after = ctx.state().map_err(failed)?;
        assert!(!after.finished, "the refused abandon wrote nothing");
        assert_eq!(
            after.last_seq, before.last_seq,
            "a refusal appends no event"
        );
        Ok(())
    }

    #[test]
    fn the_abandon_question_names_the_run_the_tasks_and_their_branches() -> Result<()> {
        let (_fixture, ctx, _mux) = end_fixture()?;
        reported_task(&ctx)?;
        let state = ctx.state().map_err(failed)?;
        let question = abandon_question(&state, &abandonable_tasks(&state));

        let run_id = state
            .run
            .as_ref()
            .context("the run started")?
            .run_id
            .clone();
        assert!(question.contains(&run_id), "{question}");
        assert!(question.contains("M4.1"), "{question}");
        assert!(question.contains("reported"), "{question}");
        assert!(
            question.contains("feature/m4-up"),
            "the branch that keeps the work is named: {question}"
        );
        assert!(
            question.contains("[y/N]"),
            "the question says what an answer looks like: {question}"
        );
        Ok(())
    }

    /// A 'no' at the question writes nothing: no event, so no closed tab and no
    /// abandoned list. The decision is taken from the answer alone, so the test
    /// needs no terminal to make it.
    #[test]
    fn answering_no_to_the_abandon_question_leaves_the_run_as_it_was() -> Result<()> {
        let (_fixture, ctx, _mux) = end_fixture()?;
        reported_task(&ctx)?;
        let before = ctx.state().map_err(failed)?;
        let abandoned = abandonable_tasks(&before);
        assert!(!abandoned.is_empty(), "there is work to leave behind");

        let err = decided(&before, &abandoned, false)
            .err()
            .context("a no refuses")?;
        assert_eq!(err.exit_code(), 2, "{err}");
        assert!(err.to_string().contains("not abandoned"), "{err}");

        let after = ctx.state().map_err(failed)?;
        assert!(!after.finished, "the run is still in flight");
        assert!(after.abandoned.is_empty(), "nothing was abandoned");
        Ok(())
    }

    #[test]
    fn finish_ends_a_run_with_nothing_in_flight() -> Result<()> {
        let fixture = Fixture::new()?;
        let ctx = fixture.ctx()?;
        finish(
            &FakeMux::default(),
            &ctx,
            Some(fixture.home.path()),
            EndRun::plain(),
        )
        .map_err(failed)?;
        assert!(ctx.state().map_err(failed)?.finished);
        Ok(())
    }

    /// A run with one task integrated, no pull request ever opened, on a run
    /// whose base is its integration branch.
    fn landed_on_the_base(ctx: &Ctx) -> Result<()> {
        started_on(ctx, "main")?;
        passed_task(ctx)?;
        ctx.commit(EventKind::Integrated {
            task: "M4.1".to_string(),
            commits: vec!["abc1234".to_string()],
        })
        .map_err(failed)?;
        Ok(())
    }

    #[test]
    fn close_ends_a_landed_run_whose_base_is_its_integration_branch() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        landed_on_the_base(&ctx)?;
        // `run finish` before the fix refused this: no pull request would ever
        // merge. Close needs no pull request and no `--abandon`.
        finish(
            &mux,
            &ctx,
            Some(fixture.home.path()),
            EndRun::finish(false, false),
        )
        .map_err(failed)?;
        let state = ctx.state().map_err(failed)?;
        assert!(state.finished);
        assert!(state.abandoned.is_empty(), "closing abandons nothing");
        Ok(())
    }

    /// A run with a separate integration branch whose one task landed through
    /// its own pull request into the base (run r1796790722's shape).
    fn landed_through_its_own_pr(ctx: &Ctx) -> Result<()> {
        passed_task(ctx)?;
        ctx.commit(EventKind::TaskPrOpened {
            task: "M4.1".to_string(),
            number: 5,
            url: "https://example.invalid/pr/5".to_string(),
            head: "feature/m4-up".to_string(),
        })
        .map_err(failed)?;
        ctx.commit(EventKind::TaskLanded {
            task: "M4.1".to_string(),
            base: "main".to_string(),
            head: "abc1234".to_string(),
            number: Some(5),
            outcome: shprd_core::event::LandOutcome::Merged,
        })
        .map_err(failed)?;
        Ok(())
    }

    #[test]
    fn close_ends_a_run_whose_tasks_landed_through_their_own_prs_and_says_why_it_is_safe()
    -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        landed_through_its_own_pr(&ctx)?;
        let before = ctx.state().map_err(failed)?;
        let run = before.run.clone().context("the run started")?;
        assert_ne!(run.base_branch, run.integration_branch, "a separate branch");
        let why = shprd_core::rules::safe_close_note(&before)
            .context("the board has a reason to give")?;
        assert!(why.contains(&run.base_branch), "{why}");
        assert!(why.contains(&run.integration_branch), "{why}");
        finish(
            &mux,
            &ctx,
            Some(fixture.home.path()),
            EndRun::finish(false, false),
        )
        .map_err(failed)?;
        let state = ctx.state().map_err(failed)?;
        assert!(state.finished);
        assert!(state.abandoned.is_empty(), "closing abandons nothing");
        Ok(())
    }

    /// The board's End run: the person's confirm there replaces the terminal
    /// question, and the unfinished task is left with its branch kept.
    #[test]
    fn end_keeps_the_branches_on_the_boards_confirm_without_a_terminal() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        reported_task(&ctx)?;
        finish(
            &mux,
            &ctx,
            Some(fixture.home.path()),
            EndRun::finish(true, false).confirmed_on_board(true),
        )
        .map_err(failed)?;
        let state = ctx.state().map_err(failed)?;
        assert!(state.finished);
        assert_eq!(state.abandoned, vec!["M4.1".to_string()]);
        Ok(())
    }

    /// An agent cannot end a run with the board's confirm: the actor check
    /// comes before the question, whatever `--confirmed` says.
    #[test]
    fn the_boards_confirm_does_not_let_an_agent_end_a_run() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        reported_task(&ctx)?;
        let before = ctx.state().map_err(failed)?;
        let err = finish(
            &mux,
            &ctx,
            Some(fixture.home.path()),
            EndRun::finish(true, false)
                .confirmed_on_board(true)
                .acting_as("claude"),
        )
        .err()
        .context("an agent must not end a run")?;
        assert!(err.to_string().contains("SHPRD_ACTOR=claude"), "{err}");
        let after = ctx.state().map_err(failed)?;
        assert!(!after.finished);
        assert_eq!(after.last_seq, before.last_seq, "nothing was written");
        Ok(())
    }

    #[test]
    fn close_still_refuses_unlanded_work_on_a_separate_integration_branch() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        passed_task(&ctx)?;
        ctx.commit(EventKind::Integrated {
            task: "M4.1".to_string(),
            commits: vec!["abc1234".to_string()],
        })
        .map_err(failed)?;
        let err = finish(
            &mux,
            &ctx,
            Some(fixture.home.path()),
            EndRun::finish(false, false),
        )
        .err()
        .context("work with a pull request to merge must not close")?;
        assert!(err.to_string().contains("pull request"), "{err}");
        assert!(err.to_string().contains("agent propose drop"), "{err}");
        Ok(())
    }

    /// A git repository with one commit on `main`, in `fixture`'s repo folder.
    fn git_repo(fixture: &Fixture) -> Result<()> {
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "t@example.invalid"],
            &["config", "user.name", "t"],
            &["commit", "-q", "--allow-empty", "-m", "first"],
        ] {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(fixture.repo.path())
                .output()?;
            anyhow::ensure!(out.status.success(), "git {args:?} failed");
        }
        Ok(())
    }

    fn start_args(integration: &str) -> RunStartArgs {
        RunStartArgs {
            run_id: "r9".to_string(),
            base: "main".to_string(),
            integration: integration.to_string(),
            from: None,
            yes: true,
        }
    }

    #[test]
    fn close_archives_the_log_and_the_next_run_starts_without_a_manual_step() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        landed_on_the_base(&ctx)?;
        let id = run_id(&ctx.state().map_err(failed)?).to_string();
        // NS11: an answer file of this run must not be met by a later run that
        // reuses the ask id.
        let asks = shprd_core::ask::AskQueue::for_repo(fixture.repo.path());
        let stale = asks
            .answer_path("T1", "review-out-2")
            .map_err(|e| anyhow!("{e:?}"))?;
        std::fs::create_dir_all(stale.parent().ok_or_else(|| anyhow!("no parent"))?)?;
        std::fs::write(&stale, r#"{"text":"old","at_ms":1}"#)?;
        let end = EndRun::finish(false, false).archiving();
        finish(&mux, &ctx, Some(fixture.home.path()), end).map_err(failed)?;
        assert!(!stale.exists(), "the run's answer files are gone");
        assert!(
            fixture
                .repo
                .path()
                .join(".shprd/runs")
                .join(format!("{id}.asks/T1/review-out-2.answer.json"))
                .is_file(),
            "they are kept with the archive"
        );
        let archived = fixture
            .repo
            .path()
            .join(".shprd/runs")
            .join(format!("{id}.jsonl"));
        assert!(archived.is_file(), "the finished log is archived");
        assert!(!ctx.log_path.exists(), "the live log is gone");
        // The archive is a whole log: it still reads as the finished run.
        let past = shprd_core::log::EventLog::open(&archived).map_err(|e| anyhow!("{e:?}"))?;
        drop(past);
        start(&ctx, &start_args("main")).map_err(failed)?;
        let state = ctx.state().map_err(failed)?;
        assert!(!state.finished);
        assert_eq!(run_id(&state), "r9");
        Ok(())
    }

    #[test]
    fn start_on_a_finished_log_archives_it_instead_of_refusing() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        landed_on_the_base(&ctx)?;
        let id = run_id(&ctx.state().map_err(failed)?).to_string();
        finish(&mux, &ctx, Some(fixture.home.path()), EndRun::plain()).map_err(failed)?;
        start(&ctx, &start_args("main")).map_err(failed)?;
        assert!(
            fixture
                .repo
                .path()
                .join(".shprd/runs")
                .join(format!("{id}.jsonl"))
                .is_file()
        );
        assert_eq!(run_id(&ctx.state().map_err(failed)?), "r9");
        Ok(())
    }

    #[test]
    fn close_refuses_when_the_archive_name_exists_and_ends_nothing() -> Result<()> {
        let (fixture, ctx, mux) = end_fixture()?;
        landed_on_the_base(&ctx)?;
        let id = run_id(&ctx.state().map_err(failed)?).to_string();
        let runs = fixture.repo.path().join(".shprd/runs");
        std::fs::create_dir_all(&runs)?;
        std::fs::write(runs.join(format!("{id}.jsonl")), "keep")?;
        let end = EndRun::finish(false, false).archiving();
        let err = finish(&mux, &ctx, Some(fixture.home.path()), end)
            .err()
            .context("an existing archive must refuse the close")?;
        assert!(err.to_string().contains("already exists"), "{err}");
        assert!(
            !ctx.state().map_err(failed)?.finished,
            "the run is not ended"
        );
        assert_eq!(
            std::fs::read_to_string(runs.join(format!("{id}.jsonl")))?,
            "keep"
        );
        Ok(())
    }

    #[test]
    fn start_refuses_an_integration_branch_the_checkout_holds_and_says_where() -> Result<()> {
        let fixture = Fixture::new()?;
        git_repo(&fixture)?;
        let ctx = fixture.empty();
        // `main` is checked out in the repository itself.
        let err = start(&ctx, &start_args("main"))
            .err()
            .context("a held branch must refuse the start")?;
        assert_eq!(err.exit_code(), 2, "{err}");
        let text = err.to_string();
        assert!(text.contains("checked out at"), "{text}");
        assert!(text.contains("one worktree at a time"), "{text}");
        assert!(
            text.contains("shprd/r9/int"),
            "the alternative is offered: {text}"
        );
        assert!(
            ctx.state().map_err(failed)?.run.is_none(),
            "a refused start writes nothing"
        );
        Ok(())
    }

    #[test]
    fn start_on_a_free_branch_works_and_says_where_int_lives() -> Result<()> {
        let fixture = Fixture::new()?;
        git_repo(&fixture)?;
        let ctx = fixture
            .empty()
            .with_home(Some(fixture.home.path().to_path_buf()));
        start(&ctx, &start_args("shprd/r9/int")).map_err(failed)?;
        let line = int_worktree_line(&ctx, "r9", "shprd/r9/int").context("a home is known")?;
        assert!(line.contains("_int"), "{line}");
        assert!(line.contains("git switch shprd/r9/int"), "{line}");
        Ok(())
    }

    #[test]
    fn start_names_the_running_run_and_the_verbs_that_end_it() -> Result<()> {
        let fixture = Fixture::new()?;
        let ctx = fixture.ctx()?;
        let err = start(&ctx, &start_args("shprd/r9/int"))
            .err()
            .context("a run is already in flight")?;
        let text = err.to_string();
        assert!(text.contains("the run has already started"), "{text}");
        assert!(text.contains(RUN), "names the run: {text}");
        assert!(text.contains("shprd run close"), "{text}");
        assert!(text.contains("shprd run finish --abandon"), "{text}");
        Ok(())
    }
}
