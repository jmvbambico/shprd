//! `shprd agent …`: planning, spawning, reporting, gating and integrating.

use std::path::Path;

use anyhow::{Context, anyhow};
use shprd_core::event::{Actor, CheckReport, EventKind, Finding, output_tail, status_line};

use crate::cli::{
    AgentCommand, EscalateArgs, GateArgs, GateOutcome, HandoffArgs, OverrideArgs, PromptArgs,
    ReportArgs, SpawnArgs, TaskAddArgs, TaskCommand, TaskStartArgs, TaskStatusArgs,
};
use crate::cmd::{emit, handoff, spawn};
use crate::ctx::{CliError, Ctx};

/// Dispatches one of the agent verbs.
///
/// `home` is the global `--home`, threaded through because spawning writes brief
/// files and worktrees under it.
pub fn dispatch(
    ctx: &Ctx,
    cmd: AgentCommand,
    home: Option<&std::path::Path>,
) -> Result<(), CliError> {
    // The coordinator chat has no task (`$SHPRD_TASK` is set only inside a
    // task's worktree), and the verbs its prompt gives it (spawn, review,
    // handoff, propose) record facts only the orchestrator may. It acts as the
    // orchestrator for those; a worker, which has a task, stays an agent and is
    // refused as before.
    let orchestrated;
    let ctx = if acts_as_orchestrator(&cmd, &ctx.actor, std::env::var_os("SHPRD_TASK").as_deref()) {
        orchestrated = ctx.as_actor(Actor::Orchestrator);
        &orchestrated
    } else {
        ctx
    };
    match cmd {
        AgentCommand::Task { cmd } => match cmd {
            TaskCommand::Add(args) => task_add(ctx, &args),
            TaskCommand::Start(args) => task_start(ctx, &args),
            TaskCommand::Report(args) => report(ctx, &args, home),
        },
        AgentCommand::Spawn(args) => spawn_cmd(ctx, &args, home),
        AgentCommand::Prompt(args) => prompt_cmd(ctx, &args, home),
        AgentCommand::Report(args) => report(ctx, &args, home),
        AgentCommand::Gate(args) => gate(ctx, &args),
        AgentCommand::ReviewVerdict(args) => crate::cmd::verdict::verdict_verb(ctx, &args, home),
        AgentCommand::Escalate(args) => escalate(ctx, &args),
        AgentCommand::Answer(args) => crate::cmd::answer::answer_verb(ctx, &args),
        AgentCommand::Override(args) => override_rule(ctx, &args),
        AgentCommand::Integrate(args) => {
            crate::cmd::integrate::verb(&spawn::real_mux(), ctx, &args, home)
        }
        AgentCommand::Handoff(args) => handoff_cmd(ctx, &args, home),
        AgentCommand::Review(args) => crate::cmd::review::review_verb(ctx, &args, home),
        AgentCommand::Propose(args) => crate::cmd::propose::propose_verb(ctx, &args),
    }
}

/// Whether `cmd` is one of the verbs the coordinator's prompt gives it.
fn is_coordinator_verb(cmd: &AgentCommand) -> bool {
    matches!(
        cmd,
        AgentCommand::Spawn(_)
            | AgentCommand::Review(_)
            | AgentCommand::Handoff(_)
            | AgentCommand::Propose(_)
            | AgentCommand::Answer(_)
    )
}

/// Whether `cmd` run by `actor` (with `$SHPRD_TASK` as `task_env`) acts as the
/// orchestrator: a coordinator verb from an agent started for no task.
fn acts_as_orchestrator(
    cmd: &AgentCommand,
    actor: &Actor,
    task_env: Option<&std::ffi::OsStr>,
) -> bool {
    is_coordinator_verb(cmd)
        && matches!(actor, Actor::Agent { .. })
        && task_env.is_none_or(|task| task.is_empty())
}

/// Adds a task to the run plan.
fn task_add(ctx: &Ctx, args: &TaskAddArgs) -> Result<(), CliError> {
    // The first task in a repository with no run starts one with the defaults, as
    // the service's own first task does: the coordinator adds tasks with this
    // verb, and nobody has typed `shprd run start`.
    // The run is opened as the engine: the integration branch it records is a
    // resource only a person, the orchestrator or the engine may record, and
    // the coordinator should never have to know whether a run exists.
    if ctx.state()?.run.is_none() {
        let engine = ctx.as_actor(Actor::Engine);
        let events =
            shprd_server::default_run(&ctx.root).map_err(|why| CliError::Invalid(anyhow!(why)))?;
        engine.commit_batch(events)?;
    }
    for line in scope_warnings(&ctx.root, &args.scope) {
        eprintln!("{line}");
    }
    if let Some(line) = overlap_warning(
        &ctx.state()?,
        args.id.as_deref().unwrap_or("the new task"),
        &args.scope,
        &args.deps,
    ) {
        eprintln!("{line}");
    }
    let mode = if args.research {
        shprd_core::event::TaskMode::Research
    } else if args.chat {
        shprd_core::event::TaskMode::Chat
    } else {
        shprd_core::event::TaskMode::Code
    };
    let kind = EventKind::TaskAdded {
        task: args.id.clone().unwrap_or_default(),
        title: args.title.clone(),
        scope: args.scope.clone(),
        acceptance: args.acceptance.clone(),
        tags: args.tags.clone(),
        skills: args.skills.clone(),
        deps: args.deps.clone(),
    };
    // Without --id the id is picked under the log's lock, so two adders at
    // once never get the same one.
    // Added with --queue, the task is held in the same write; otherwise it starts.
    let event = ctx.commit_task_added(args.id.clone(), kind, args.queue, mode)?;
    // A task that starts is started by the service now, not at its next
    // interval: nobody has to run `shprd tick`.
    if !args.queue {
        shprd_server::tick::request_tick(&ctx.root);
    }
    if !ctx.json
        && let EventKind::TaskAdded { task, .. } = &event.kind
    {
        // The coordinator reads the assigned id off this line.
        println!("task {task}");
    }
    emit(ctx, &event)
}

/// Releases a queued task's hold and asks the service for a pass, so it starts now.
fn task_start(ctx: &Ctx, args: &TaskStartArgs) -> Result<(), CliError> {
    let state = ctx.state()?;
    let task = state.tasks.get(&args.task).ok_or_else(|| {
        CliError::Invalid(anyhow!(
            "task {:?} is not in the run's plan: `shprd status` lists them",
            args.task
        ))
    })?;
    if !task.held {
        if !ctx.json {
            println!("task {} is not held: the service starts it", args.task);
        }
        return Ok(());
    }
    let event = ctx.commit(EventKind::TaskHold {
        task: args.task.clone(),
        held: false,
    })?;
    shprd_server::tick::request_tick(&ctx.root);
    if !ctx.json {
        println!("task {} released: the service starts it now", args.task);
    }
    emit(ctx, &event)
}

/// One warning per scope entry that matches nothing in the repository, with
/// the nearest real path when there is one.
fn scope_warnings(root: &Path, scope: &[String]) -> Vec<String> {
    scope
        .iter()
        .filter_map(|raw| {
            let entry = shprd_core::scope::normalize(raw).ok()?;
            let near = shprd_core::scope::nearest_existing(root, &entry)?;
            Some(if near.is_empty() || near == entry {
                format!("warning: scope path {entry:?} matches nothing in the repository")
            } else {
                format!(
                    "warning: scope path {entry:?} matches nothing in the repository; \
                     did you mean {near:?}?"
                )
            })
        })
        .collect()
}

/// One line when the new task `id` declares paths an unfinished task also
/// declares and depends on none of them, or `None`.
///
/// Declared paths are a hint, not a lock, so such tasks run side by side and a
/// real clash is caught when the second one lands. The line is a warning, never
/// a refusal: the coordinator adds a dependency when the two will rewrite the
/// same code.
fn overlap_warning(
    state: &shprd_core::state::RunState,
    id: &str,
    scope: &[String],
    deps: &[String],
) -> Option<String> {
    use shprd_core::state::TaskStatus;
    let mine: Vec<String> = scope
        .iter()
        .filter_map(|path| shprd_core::scope::normalize(path).ok())
        .collect();
    let shared: Vec<&str> = state
        .tasks
        .iter()
        .filter(|(other, task)| {
            other.as_str() != id
                && !deps.contains(other)
                && !matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped)
                && shprd_core::scope::overlaps(&mine, &task.scope)
        })
        .map(|(other, _)| other.as_str())
        .collect();
    (!shared.is_empty()).then(|| {
        format!(
            "warning: {id} shares paths with {} and has no dependency on {}: they will run \
             side by side, and a clash is sent back when the second one lands",
            shared.join(", "),
            if shared.len() == 1 { "it" } else { "them" }
        )
    })
}

/// Spawns an agent for a task attempt, or records one a human set up by hand.
fn spawn_cmd(ctx: &Ctx, args: &SpawnArgs, home: Option<&Path>) -> Result<(), CliError> {
    if args.record_only {
        return record_only(ctx, args);
    }
    let mux = spawn::real_mux();
    let env = spawn::build_env(ctx, home)?;
    // The start lock is held from the cap check to the recorded attempt, so two
    // starts cannot both see a free slot.
    let name = spawn::repo_name(&ctx.root)?;
    let _lock = crate::cmd::run_lock::lock_start_in(&env.home, &ctx.root, &name, &env.run)?;
    if let Some(queued) = spawn::queued_for_slot(&env, &ctx.state()?, &args.task) {
        println!("{}", spawn::queue_start(ctx, home, &args.task, queued));
        return Ok(());
    }
    let request = spawn::SpawnRequest {
        task: args.task.clone(),
        agent: args.agent.clone(),
        effort: args.effort.clone(),
    };
    let report = spawn::spawn_locked(&mux, &env, &request, &_lock)?;
    print_report(ctx, &report);
    sync_dagr(ctx);
    Ok(())
}

/// Hands a task from one agent to the next.
fn handoff_cmd(ctx: &Ctx, args: &HandoffArgs, home: Option<&Path>) -> Result<(), CliError> {
    handoff::handoff_verb(ctx, args, home)
}

/// Records an attempt whose worktree and tab a human set up, with no side
/// effects of its own.
fn record_only(ctx: &Ctx, args: &SpawnArgs) -> Result<(), CliError> {
    let (Some(attempt), Some(worktree), Some(branch)) =
        (args.attempt, args.worktree.as_ref(), args.branch.as_ref())
    else {
        return Err(CliError::other(anyhow!(
            "--record-only needs --attempt, --worktree and --branch"
        )));
    };
    let agent = args.agent.clone().ok_or_else(|| {
        CliError::other(anyhow!("--record-only needs --agent (<program>/<model>)"))
    })?;
    let (agent, model) = match agent.split_once('/') {
        Some((program, model)) if !model.is_empty() => {
            (program.to_string(), Some(model.to_string()))
        }
        _ => (agent, None),
    };
    let kind = EventKind::Spawned {
        task: args.task.clone(),
        attempt,
        agent,
        model,
        worktree: worktree.to_string_lossy().to_string(),
        branch: branch.clone(),
    };
    let event = ctx.commit(kind)?;
    emit(ctx, &event)
}

/// Prints what a spawn did: JSON when asked, else one short human line.
///
/// A retry first names the ref the attempt it replaced was archived under, so
/// the human can see the old work is still reachable — and, in JSON mode, that
/// line goes to stderr because stdout is the document.
fn print_report(ctx: &Ctx, report: &spawn::SpawnReport) {
    if ctx.json {
        let value = serde_json::json!({
            "archived": report.replaced.as_ref().map(|earlier| earlier.ref_name.clone()),
            "replaced_attempt": report.replaced.as_ref().map(|earlier| earlier.attempt),
            "task": report.task,
            "attempt": report.attempt,
            "agent": report.agent,
            "model": report.model,
            "worktree": report.worktree.display().to_string(),
            "branch": report.branch,
            "tab": report.tab,
            "brief": report.brief.display().to_string(),
            "skills": report.skills,
            "warnings": report.warnings,
        });
        println!("{value}");
        return;
    }
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    if let Some(replaced) = &report.replaced {
        let line = replaced.line(&report.task);
        println!("{line}");
    }
    println!(
        "ok spawned {} with {} in {} (tab {:?})",
        shprd_core::event::attempt_label(&report.task, report.attempt),
        report.agent,
        report.worktree.display(),
        report.tab
    );
}

/// Rewrites the dagr document, warning on stderr when that fails.
///
/// Shared with `shprd serve`: a write made through the API is a write the same
/// way a CLI write is, so it leaves the same document behind.
pub(crate) fn sync_dagr(ctx: &Ctx) {
    deliver_worker_notes(ctx);
    if ctx.no_dagr {
        return;
    }
    if let Err(err) = crate::cmd::dagr::sync(ctx) {
        eprintln!("warning: dagr sync failed: {err}");
    }
}

/// How many sends a note gets before the person is told it never arrived.
const NOTE_SEND_CAP: u32 = 5;

/// What one try at typing a note into its task's worker came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteSend {
    /// The worker's terminal took the note.
    Sent,
    /// The task has no live worker: its next brief says what the note said.
    NoWorker,
    /// A live worker's terminal refused the write; worth trying again.
    Failed,
}

/// Types every queued worker note into its task's live worker.
///
/// A note is skipped only when the task has no live worker: the next attempt's
/// brief is built from the log, which holds what the note said. A failed
/// write to a live worker leaves the note pending for the next pass, up to
/// [`NOTE_SEND_CAP`] tries, after which the person is told in plain words. A
/// note is settled as sent only when it was delivered, so nothing is typed twice.
pub(crate) fn deliver_worker_notes(ctx: &Ctx) {
    let notes = shprd_core::ask::WorkerNotes::for_repo(&ctx.root);
    let pending = notes.pending();
    if pending.is_empty() {
        return;
    }
    let mux = spawn::real_mux();
    let home = crate::ctx::resolve_home(None).ok();
    let reader = Ctx::new(
        ctx.root.clone(),
        shprd_core::event::Actor::Human,
        false,
        true,
    );
    let told = deliver_notes_with(&notes, &pending, |note| {
        let Some(home) = &home else {
            return NoteSend::NoWorker;
        };
        let Ok(pane) = spawn::task_pane(&*mux, home, &reader, &note.task) else {
            return NoteSend::NoWorker;
        };
        match mux.write(&pane, &shprd_watch::records::from_shprd(&note.text), true) {
            Ok(()) => NoteSend::Sent,
            Err(_) => NoteSend::Failed,
        }
    });
    for task in told {
        let status = EventKind::TaskStatus {
            task,
            message: status_line("could not deliver a note to the worker"),
            progress: None,
        };
        let _ = ctx.commit(status);
    }
}

/// Runs one delivery pass over `pending` with `send`, settling what is final.
///
/// Returns the tasks whose note ran out of tries, for the caller to tell the
/// person about. The try count lives beside the note, so it survives passes.
pub(crate) fn deliver_notes_with(
    notes: &shprd_core::ask::WorkerNotes,
    pending: &[shprd_core::ask::WorkerNote],
    mut send: impl FnMut(&shprd_core::ask::WorkerNote) -> NoteSend,
) -> Vec<String> {
    let mut gave_up = Vec::new();
    for note in pending {
        let tries_file = note.path.with_extension("tries");
        match send(note) {
            NoteSend::Sent => {
                notes.settle(note, true);
                let _ = std::fs::remove_file(&tries_file);
            }
            NoteSend::NoWorker => {
                notes.settle(note, false);
                let _ = std::fs::remove_file(&tries_file);
            }
            NoteSend::Failed => {
                let tries = std::fs::read_to_string(&tries_file)
                    .ok()
                    .and_then(|text| text.trim().parse::<u32>().ok())
                    .unwrap_or(0)
                    + 1;
                if tries >= NOTE_SEND_CAP {
                    notes.settle(note, false);
                    let _ = std::fs::remove_file(&tries_file);
                    gave_up.push(note.task.clone());
                } else {
                    let _ = std::fs::write(&tries_file, tries.to_string());
                }
            }
        }
    }
    gave_up
}

/// Types one turn of input into the tab a spawned agent is working in.
fn prompt_cmd(ctx: &Ctx, args: &PromptArgs, home: Option<&Path>) -> Result<(), CliError> {
    let mux = spawn::real_mux();
    spawn::prompt(&mux, &ctx.root, home, &args.task, &args.text)?;
    if ctx.json {
        let value = serde_json::json!({ "task": args.task, "prompted": true });
        println!("{value}");
    } else {
        println!("ok prompted {} in its tab", args.task);
    }
    Ok(())
}

/// Starts an agent on a task, for the service's tick.
///
/// It is [`spawn_cmd`] without the printing: the tick runs the same spawn the
/// verb does — the same worktree, tab, brief and ledger events — and answers
/// with one line about what happened instead of writing to stdout, because a
/// service has no terminal to write to.
///
/// `SHPRD_TICK_RECORD_ONLY` makes it record the attempt without a worktree, a
/// tab or a CLI. Only a test sets it: the integration tests have no multiplexer
/// and no installed agent, and what they assert is that the tick started the
/// task, not that a terminal appeared.
pub(crate) fn start_for_tick(
    ctx: &Ctx,
    home: &Path,
    task: &str,
    held: &crate::cmd::run_lock::StartLock,
) -> Result<String, String> {
    if record_only_for_tick() {
        return record_attempt_only(ctx, home, task);
    }
    let mux = spawn::real_mux();
    let env = spawn::build_env(ctx, Some(home)).map_err(|err| err.to_string())?;
    let state = ctx.state().map_err(|err| err.to_string())?;
    if let Some(queued) = spawn::queued_for_slot(&env, &state, task) {
        return Ok(spawn::queue_start(ctx, Some(home), task, queued));
    }
    let request = spawn::SpawnRequest {
        task: task.to_string(),
        agent: None,
        effort: None,
    };
    let report = match spawn::spawn_locked(&mux, &env, &request, held) {
        Ok(report) => report,
        Err(err) => return tick_outcome(err),
    };
    let warnings = match report.warnings.is_empty() {
        true => String::new(),
        false => format!(" ({})", report.warnings.join("; ")),
    };
    Ok(format!(
        "started {} with {} in {} (tab {:?}){warnings}",
        shprd_core::event::attempt_label(&report.task, report.attempt),
        report.agent,
        report.worktree.display(),
        report.tab
    ))
}

/// Maps a refused start to the tick's answer.
///
/// A start another start already holds is no failure: it answers as a line, so
/// the pass plans the same step again and no "send-back failed" card is raised
/// for it (NS30). Every other error stays one.
pub(crate) fn tick_outcome(err: crate::ctx::CliError) -> Result<String, String> {
    if let crate::ctx::CliError::Invalid(inner) = &err
        && let Some(held) = inner.downcast_ref::<spawn::AlreadyStarting>()
    {
        return Ok(format!(
            "{} is already being started; the next pass tries again",
            held.task
        ));
    }
    Err(err.to_string())
}

/// Environment variable that makes a tick's start record the attempt only.
#[cfg(debug_assertions)]
pub(crate) const RECORD_ONLY_ENV: &str = "SHPRD_TICK_RECORD_ONLY";

/// True when the environment asks for a record-only start, in a debug build.
fn record_only_for_tick() -> bool {
    #[cfg(debug_assertions)]
    {
        std::env::var_os(RECORD_ONLY_ENV).is_some_and(|value| value == "1")
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

/// Records the attempt a start would have made, and starts nothing.
///
/// The event is the one a spawn appends, so a task the tick started this way
/// reads as Working and everything downstream — the derived status, the next
/// pass, the landing — behaves exactly as it would with a live agent.
fn record_attempt_only(ctx: &Ctx, home: &Path, task: &str) -> Result<String, String> {
    let state = ctx.state().map_err(|err| err.to_string())?;
    let found = state
        .tasks
        .get(task)
        .ok_or_else(|| format!("no task {task:?} in this run"))?;
    let attempt = found.attempts.len() as u32 + 1;
    let run = state
        .run
        .as_ref()
        .ok_or_else(|| String::from("no run yet"))?;
    // The worktree is real, cut from the run's integration branch exactly as a
    // spawn cuts it: a test has to commit in it to make a landing possible, and
    // a landing reads the branch's head there.
    let layout = shprd_git::worktree::Layout::from_settings(home, &ctx.root);
    // A retry takes the same path and the same branch as the attempt it
    // replaces, so the failed one is archived and removed first, exactly as a
    // real spawn does it (`spawn::replace_previous`). This is what lets a test
    // of a send-back record the second attempt at all.
    if let Some(previous) = found.latest_attempt() {
        let path = layout.path(
            &ctx.root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            &run.run_id,
            task,
        );
        let archive = shprd_git::archive::archive_ref_for_attempt(&run.run_id, task, previous.n);
        if shprd_git::git::Git::new(&ctx.root)
            .branch_exists(&previous.branch)
            .unwrap_or(false)
        {
            let archived =
                shprd_git::archive::free_attempt_ref(&ctx.root, &previous.branch, &archive)
                    .and_then(|free| {
                        shprd_git::archive::archive_attempt(&ctx.root, &previous.branch, &free)
                    });
            if let Err(err) = archived {
                return Err(format!("the previous attempt could not be archived: {err}"));
            }
        }
        let _ = shprd_git::worktree::remove_worktree_only(&ctx.root, &layout, &path, true);
        let _ = shprd_git::worktree::delete_branch(&ctx.root, &layout, &previous.branch);
    }
    let created = shprd_git::worktree::create(
        &ctx.root,
        &layout,
        &run.run_id,
        task,
        &run.integration_branch,
    )
    .map_err(|err| err.to_string())?;
    ctx.commit(EventKind::Spawned {
        task: task.to_string(),
        attempt,
        agent: String::from("recorded"),
        model: None,
        worktree: created.path.display().to_string(),
        branch: created.branch.clone(),
    })
    .map_err(|err| err.to_string())?;
    Ok(format!(
        "recorded {} on {} in {}",
        shprd_core::event::attempt_label(task, attempt),
        created.branch,
        created.path.display()
    ))
}

/// Records a short progress line for a task.
///
/// This is the verb a worker calls to say where it is. It appends under the
/// log's lock like every other write, so several agents can record one at once,
/// and it stores a capped one-line message rather than whatever was passed: a
/// pasted agent message must not become an event.
pub fn task_status(ctx: &Ctx, args: &TaskStatusArgs) -> Result<(), CliError> {
    let kind = EventKind::TaskStatus {
        task: args.task.clone(),
        message: status_line(&args.msg),
        progress: args.progress,
    };
    let event = ctx.commit(kind)?;
    emit(ctx, &event)
}

/// Records an agent's report for an attempt.
///
/// A proof is an artifact a person and the reviewer can look at, and the
/// reviewer reads the packet from outside the worktree: a path outside the
/// attempt's own worktree is refused, before anything is written, so a proof is
/// always something the reviewer can open.
fn report(ctx: &Ctx, args: &ReportArgs, home: Option<&Path>) -> Result<(), CliError> {
    let mode = task_mode(ctx, &args.task);
    if !mode.changes_code() {
        return report_read_only(ctx, args, mode);
    }
    if args.findings.is_some() || args.findings_file.is_some() {
        return Err(CliError::Invalid(anyhow!(
            "--findings is for a research task; {} is a code task: describe the work in --summary",
            args.task
        )));
    }
    let mut checks = args
        .checks
        .iter()
        .map(|spec| parse_check(spec))
        .collect::<Result<Vec<CheckReport>, CliError>>()?;
    // A repository that names its check commands has shprd run them: what the
    // worker passed with `--check` is then not what is judged.
    let engine_ran = matches!(args.status, crate::cli::StatusArg::Completed)
        && !check_commands(ctx, home).is_empty();
    if engine_ran {
        checks = run_engine_checks(ctx, args, home)?;
    }
    // Paths read relative to the worker's checkout, as the baseline's do.
    let checks = match std::env::current_dir() {
        Ok(here) => relativize_checks(checks, &here),
        Err(_) => checks,
    };
    let checks = match ctx.state() {
        Ok(state) => label_pre_existing(&state.gate_baselines, checks),
        Err(_) => checks,
    };
    let proofs = proof_paths(ctx, args)?;
    if matches!(args.status, crate::cli::StatusArg::Completed) {
        refuse_forbidden_commits(ctx, args)?;
        refuse_commit_not_head(ctx, args)?;
        refuse_uncommitted_hand_in(ctx, args)?;
    }
    let kind = EventKind::Reported {
        task: args.task.clone(),
        attempt: args.attempt,
        status: args.status.into(),
        summary: args.summary.clone(),
        tests: args.tests.clone(),
        checks,
        changed_paths: args.changed.clone(),
        commit: args.commit.clone(),
        skills_used: args.skills_used.clone(),
        proofs,
    };
    let event = ctx.commit(kind)?;
    emit(ctx, &event)
}

/// The mode of `task`, or code when the run or the task is not readable (the
/// rules judge the rest).
fn task_mode(ctx: &Ctx, task: &str) -> shprd_core::event::TaskMode {
    ctx.state()
        .ok()
        .and_then(|state| state.tasks.get(task).map(|found| found.mode))
        .unwrap_or_default()
}

/// A research or chat task's hand-in: no checks, no commit, nothing to land.
///
/// The worker investigates or talks and changes nothing, so the hand-in is its
/// words: the summary, and for research the findings. A branch that is ahead
/// of the run's integration branch is a stray commit and is refused, so the
/// worker removes it and hands in again.
fn report_read_only(
    ctx: &Ctx,
    args: &ReportArgs,
    mode: shprd_core::event::TaskMode,
) -> Result<(), CliError> {
    let completed = matches!(args.status, crate::cli::StatusArg::Completed);
    if completed {
        refuse_stray_commits(ctx, args, mode)?;
    }
    let findings = read_research_findings(args)?;
    if findings.is_some() && mode != shprd_core::event::TaskMode::Research {
        return Err(CliError::Invalid(anyhow!(
            "--findings is for a research task; {} is a {} task: say it in --summary",
            args.task,
            mode.as_str()
        )));
    }
    let mut kinds = Vec::new();
    if let Some(text) = findings {
        kinds.push(EventKind::FindingsRecorded {
            task: args.task.clone(),
            attempt: args.attempt,
            text,
        });
    }
    kinds.push(EventKind::Reported {
        task: args.task.clone(),
        attempt: args.attempt,
        status: args.status.into(),
        summary: args.summary.clone(),
        tests: args.tests.clone(),
        checks: Vec::new(),
        changed_paths: args.changed.clone(),
        commit: args.commit.clone(),
        skills_used: args.skills_used.clone(),
        proofs: proof_paths(ctx, args)?,
    });
    let events = ctx.commit_batch(kinds)?;
    match events.last() {
        Some(event) => emit(ctx, event),
        None => Ok(()),
    }
}

/// The findings the hand-in carries: `--findings`, or the file `--findings-file`
/// names. Empty text is none.
fn read_research_findings(args: &ReportArgs) -> Result<Option<String>, CliError> {
    let text = match (&args.findings, &args.findings_file) {
        (Some(text), _) => text.clone(),
        (None, Some(path)) => std::fs::read_to_string(path).map_err(|err| {
            CliError::Invalid(anyhow!("cannot read --findings-file {path}: {err}"))
        })?,
        (None, None) => return Ok(None),
    };
    let text = text.trim().to_owned();
    Ok((!text.is_empty()).then_some(text))
}

/// Refuses a research or chat hand-in whose branch carries a commit of its own:
/// such a task changes nothing in the repository.
fn refuse_stray_commits(
    ctx: &Ctx,
    args: &ReportArgs,
    mode: shprd_core::event::TaskMode,
) -> Result<(), CliError> {
    let Ok(state) = ctx.state() else {
        return Ok(());
    };
    let Some(run) = state.run.as_ref() else {
        return Ok(());
    };
    let Some(attempt) = state
        .tasks
        .get(&args.task)
        .and_then(|task| task.attempts.iter().find(|found| found.n == args.attempt))
    else {
        return Ok(());
    };
    let tree = Path::new(&attempt.worktree);
    if !tree.is_dir() {
        return Ok(());
    }
    let range = format!("{}..HEAD", run.integration_branch);
    // Merges of the integration branch into the branch are not the worker's own work.
    let own = shprd_git::git::Git::new(tree)
        .run(&["log", "--no-merges", "--format=%h %s", &range])
        .map_err(|err| {
            CliError::Invalid(anyhow!(
                "task {} is not handed in: git could not say whether its branch holds commits ({err})",
                args.task
            ))
        })?;
    let own = own.trim();
    if own.is_empty() {
        return refuse_dirty_read_only(args, mode, tree);
    }
    Err(CliError::Invalid(anyhow!(
        "task {} is a {} task and changes nothing in the repository, but its branch holds \
         commits of its own:\n{own}\nRemove them (`git reset --hard {}`), then report again",
        args.task,
        mode.as_str(),
        run.integration_branch
    )))
}

/// Refuses a research or chat hand-in whose worktree holds staged, unstaged or
/// untracked changes (git-ignored files such as `.shprd/` do not count).
fn refuse_dirty_read_only(
    args: &ReportArgs,
    mode: shprd_core::event::TaskMode,
    tree: &Path,
) -> Result<(), CliError> {
    match has_unrecorded_work(tree) {
        Ok(false) => Ok(()),
        Ok(true) => Err(CliError::Invalid(anyhow!(
            "task {} is a {} task and changes nothing in the repository, but its worktree has \
             staged, unstaged or untracked changes. Discard them (`git checkout -- . && git \
             clean -fd`), then report again",
            args.task,
            mode.as_str()
        ))),
        Err(err) => Err(CliError::Invalid(anyhow!(
            "task {} is not handed in: git could not say whether its worktree has changes ({err})",
            args.task
        ))),
    }
}

/// The repository's check commands (`tasks.check_command`, one per line).
///
/// Unreadable settings name none: the worker's own `--check` results are judged
/// then, as for a repository that sets no command.
fn check_commands(ctx: &Ctx, home: Option<&Path>) -> Vec<String> {
    let home = match home {
        Some(home) => home.to_path_buf(),
        None => match crate::ctx::resolve_home(None) {
            Ok(home) => home,
            Err(_) => return Vec::new(),
        },
    };
    shprd_core::settings::Loaded::read(&home, Some(&ctx.root))
        .map(|loaded| loaded.resolve(None).tasks().check_command)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Seconds one check command may take before it is killed.
const CHECK_STEP_SECS: u64 = 1800;

/// Runs the repository's check commands in the attempt's worktree and returns
/// what each did, or refuses the hand-in when one failed.
///
/// Every command runs even after a failure, so the worker gets all of the
/// output in one go. Any failing or timed-out command refuses, even one that
/// also fails on the base (it is still labelled pre-existing in the output). The refusal sends the task back
/// to the worker (the verb returns an error its program shows) and records
/// the failures as a status line, so no review round is spent and the log
/// names what failed.
fn run_engine_checks(
    ctx: &Ctx,
    args: &ReportArgs,
    home: Option<&Path>,
) -> Result<Vec<CheckReport>, CliError> {
    let commands = check_commands(ctx, home);
    let state = ctx.state().ok();
    let worktree = state
        .as_ref()
        .and_then(|state| state.tasks.get(&args.task))
        .and_then(|task| task.attempts.iter().find(|found| found.n == args.attempt))
        .map(|attempt| std::path::PathBuf::from(&attempt.worktree))
        .filter(|path| path.is_dir());
    let Some(worktree) = worktree else {
        return Err(CliError::Invalid(anyhow!(
            "cannot run the repository's checks: attempt {} of {} has no worktree on disk; \
             hand in from the task's own worktree",
            args.attempt,
            args.task
        )));
    };
    // The checks build in the task's own folder, as the worker's own builds do.
    let cache_env = build_cache_env(ctx, home, &worktree, &args.task);
    let run_all = || -> Vec<CheckReport> {
        commands
            .iter()
            .map(|command| {
                let run = shprd_git::gate::run_gate(
                    &worktree,
                    std::slice::from_ref(command),
                    std::time::Duration::from_secs(CHECK_STEP_SECS),
                    &cache_env,
                );
                let step = run.steps.into_iter().next();
                CheckReport {
                    gate: String::from("check"),
                    command: command.clone(),
                    exit_code: step.as_ref().and_then(|step| step.exit_code),
                    output_tail: step.map(|step| step.output_tail).unwrap_or_default(),
                    pre_existing: None,
                }
            })
            .collect()
    };
    // A check that fails because the disk is full is not the code's fault: wait
    // for space and run them again rather than send the worker back for it.
    let ran = run_checks_retrying(run_all, || wait_for_disk_space(ctx, home, &worktree));
    let ran = relativize_checks(ran, &worktree);
    let ran = match state {
        Some(state) => label_pre_existing(&state.gate_baselines, ran),
        None => ran,
    };
    let failed: Vec<&CheckReport> = ran
        .iter()
        .filter(|check| check.exit_code != Some(0))
        .collect();
    if failed.is_empty() {
        return Ok(ran);
    }
    let mut text = String::from("shprd ran the repository's checks and some failed:\n");
    for check in &failed {
        let exit = check
            .exit_code
            .map_or_else(|| String::from("timed out"), |code| format!("exit {code}"));
        text.push_str(&format!(
            "\n$ {} ({exit})\n{}\n",
            check.command, check.output_tail
        ));
    }
    text.push_str("\nFix them, commit, and hand in again; this did not use a review round.");
    let names = failed
        .iter()
        .map(|check| check.command.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    // Record every command, exit code and output tail in the log. If the write
    // fails the error is returned together with the full output, so the details
    // are never silently lost.
    if let Err(err) = ctx.commit(EventKind::ChecksFailed {
        task: args.task.clone(),
        attempt: args.attempt,
        checks: ran.clone(),
    }) {
        return Err(CliError::Other(anyhow!(
            "could not record the failed checks in the log ({err}); the failures were:\n{text}"
        )));
    }
    let _ = ctx.commit(EventKind::TaskStatus {
        task: args.task.clone(),
        message: status_line(&format!("hand-in checks failed: {names}")),
        progress: None,
    });
    Err(CliError::Invalid(anyhow!(text)))
}

/// The environment that points a check's build tools at the run's shared cache
/// (`tasks.build_cache`); empty when nothing is shared or the run is unknown.
fn build_cache_env(
    ctx: &Ctx,
    home: Option<&Path>,
    worktree: &Path,
    task: &str,
) -> Vec<(String, Option<String>)> {
    use shprd_core::settings::Loaded;

    let Ok(home) = crate::ctx::resolve_home(home) else {
        return Vec::new();
    };
    let Ok(loaded) = Loaded::read(&home, Some(&ctx.root)) else {
        return Vec::new();
    };
    let Ok(state) = ctx.state() else {
        return Vec::new();
    };
    let (Some(run), Ok(repo_name)) = (state.run.as_ref(), crate::cmd::land::repo_name(ctx)) else {
        return Vec::new();
    };
    let layout = shprd_git::worktree::Layout::from_settings(&home, &ctx.root);
    shprd_git::build_cache::env(
        &loaded.resolve(None).tasks().build_cache,
        worktree,
        &layout,
        &repo_name,
        &run.run_id,
        task,
    )
}

/// How many times checks that ran out of disk are run again.
const NO_SPACE_RETRIES: u32 = 3;

/// Runs `run_all`; while a failing check says the disk was full and `wait`
/// reports that space is back, runs it again (at most [`NO_SPACE_RETRIES`]
/// times). Returns the last run.
fn run_checks_retrying(
    run_all: impl Fn() -> Vec<CheckReport>,
    wait: impl Fn() -> bool,
) -> Vec<CheckReport> {
    let mut ran = run_all();
    for _ in 0..NO_SPACE_RETRIES {
        let out_of_space = ran.iter().any(|check| {
            check.exit_code != Some(0) && shprd_server::disk::is_no_space(&check.output_tail)
        });
        if !out_of_space || !wait() {
            break;
        }
        ran = run_all();
    }
    ran
}

/// Waits (up to half an hour) for the disk holding the worktree root to be back
/// above `tasks.min_free_gb`.
fn wait_for_disk_space(ctx: &Ctx, home: Option<&Path>, worktree: &Path) -> bool {
    let home = match home {
        Some(home) => home.to_path_buf(),
        None => match crate::ctx::resolve_home(None) {
            Ok(home) => home,
            Err(_) => return false,
        },
    };
    let floor_gb = shprd_core::settings::Loaded::read(&home, Some(&ctx.root))
        .map(|loaded| loaded.resolve(None).tasks().min_free_gb)
        .unwrap_or(0);
    shprd_server::disk::wait_for_space(
        &shprd_server::disk::df_free_space(),
        worktree,
        floor_gb.max(1),
        std::time::Duration::from_secs(1800),
        std::time::Duration::from_secs(15),
        &std::thread::sleep,
    )
}

/// Strips the worker's checkout folder from each failing check's output, so its
/// failure fingerprint matches the base's across checkout folders.
fn relativize_checks(checks: Vec<CheckReport>, root: &std::path::Path) -> Vec<CheckReport> {
    checks
        .into_iter()
        .map(|mut check| {
            if check.exit_code != Some(0) {
                check.output_tail = shprd_core::baseline::relativize(&check.output_tail, root);
            }
            check
        })
        .collect()
}

/// Labels a failing check that failed no worse on the base as pre-existing.
///
/// The check keeps its real exit code and output; the label is for the card
/// and the PR body, and the rules re-judge against the event log's baseline
/// before accepting the hand-in.
fn label_pre_existing(
    baselines: &shprd_core::baseline::Baselines,
    checks: Vec<CheckReport>,
) -> Vec<CheckReport> {
    checks
        .into_iter()
        .map(|mut check| {
            if check.exit_code != Some(0) {
                check.pre_existing =
                    shprd_core::baseline::excuse(baselines, &check.command, &check.output_tail);
                if baselines.stale {
                    check.output_tail = format!(
                        "{}\n[{}]",
                        check.output_tail.trim_end(),
                        shprd_core::baseline::STALE_NOTE
                    );
                }
            }
            check
        })
        .collect()
}

/// Refuses a completed hand-in whose `--commit` is not the branch's `HEAD`.
///
/// The review, the approval and the landing all judge the commit a hand-in
/// names; one that is not the tip leaves the task held for good. It fails
/// closed: a state, an attempt or a worktree this cannot read refuses the
/// hand-in rather than letting an unchecked commit through.
fn refuse_commit_not_head(ctx: &Ctx, args: &ReportArgs) -> Result<(), CliError> {
    let Some(commit) = args.commit.as_deref() else {
        return Ok(());
    };
    let state = ctx.state().map_err(|err| {
        CliError::Invalid(anyhow!(
            "cannot check --commit {commit} against the branch: the run state is unreadable ({err})"
        ))
    })?;
    let attempt = state
        .tasks
        .get(&args.task)
        .and_then(|task| task.attempts.iter().find(|found| found.n == args.attempt))
        .ok_or_else(|| {
            CliError::Invalid(anyhow!(
                "cannot check --commit {commit}: {} attempt {} is not on record",
                args.task,
                args.attempt
            ))
        })?;
    let head = shprd_git::git::Git::new(&attempt.worktree)
        .head_sha()
        .map_err(|err| {
            CliError::Invalid(anyhow!(
                "cannot check --commit {commit}: the worktree's HEAD is unreadable ({err}); omit --commit if there is nothing to name"
            ))
        })?;
    if shprd_core::tick::same_commit(commit, &head) {
        return Ok(());
    }
    Err(CliError::Invalid(anyhow!(
        "refusing --commit {commit}: the branch is at {head}; commit your work and pass the HEAD commit, or omit --commit"
    )))
}

/// Refuses a completed hand-in whose branch commits a path no task may commit
/// (see [`shprd_core::scope::forbidden`]), back to the worker, with no card.
///
/// The rule on the event judges the worker's `--changed` list; this reads the
/// branch's real diff against the run's integration branch, so a file the
/// worker left off the list is caught too. Best effort: a branch git cannot
/// read here (no worktree, no run yet) leaves the judging to the rule.
fn refuse_forbidden_commits(ctx: &Ctx, args: &ReportArgs) -> Result<(), CliError> {
    let Ok(state) = ctx.state() else {
        return Ok(());
    };
    let Some(run) = state.run.as_ref() else {
        return Ok(());
    };
    let Some(attempt) = state
        .tasks
        .get(&args.task)
        .and_then(|task| task.attempts.iter().find(|found| found.n == args.attempt))
    else {
        return Ok(());
    };
    let Ok(changed) =
        shprd_git::changed::task_changes(&ctx.root, &run.integration_branch, &attempt.branch)
    else {
        return Ok(());
    };
    for path in changed {
        if let Some(why) = shprd_core::scope::forbidden(&path) {
            return Err(CliError::Refused(
                shprd_core::rules::RuleError::ForbiddenPath {
                    task: args.task.clone(),
                    path,
                    why,
                },
            ));
        }
    }
    Ok(())
}

/// Refuses a completed hand-in whose worktree still holds a tracked change or a
/// new (not ignored) file that was never committed.
///
/// Uncommitted work exists nowhere else: it would be reviewed as an empty diff
/// and settle as "nothing to merge", and the cleanup that follows would delete
/// the only copy. A branch with no commit at all is still accepted: "nothing
/// to change" is a real outcome the landing records as such. Best effort,
/// like [`refuse_forbidden_commits`]: a worktree or branch git cannot read
/// leaves the judging to the rules.
fn refuse_uncommitted_hand_in(ctx: &Ctx, args: &ReportArgs) -> Result<(), CliError> {
    let Ok(state) = ctx.state() else {
        return Ok(());
    };
    let Some(attempt) = state
        .tasks
        .get(&args.task)
        .and_then(|task| task.attempts.iter().find(|found| found.n == args.attempt))
    else {
        return Ok(());
    };
    let tree = Path::new(&attempt.worktree);
    if tree.is_dir() {
        match has_unrecorded_work(tree) {
            Ok(false) => {}
            Ok(true) => {
                return Err(CliError::Invalid(anyhow!(
                    "task {} is not handed in: its worktree has uncommitted changes or new \
                     files that were never committed. Commit them, then report again",
                    args.task
                )));
            }
            // Git failing is not "nothing uncommitted": refuse, never fail open.
            Err(err) => {
                return Err(CliError::Invalid(anyhow!(
                    "task {} is not handed in: git could not say whether its worktree has \
                     uncommitted work ({err}). Fix that, then report again",
                    args.task
                )));
            }
        }
    }
    Ok(())
}

/// True when the worktree holds a tracked change or a new file that git does
/// not ignore (`.shprd/` and build output are ignored, so they never count).
fn has_unrecorded_work(tree: &Path) -> Result<bool, shprd_git::git::GitError> {
    shprd_git::git::Git::new(tree)
        .run(&["status", "--porcelain", "--untracked-files=normal"])
        .map(|dirty| !dirty.trim().is_empty())
}

/// The proofs a hand-in records, refused when one is outside the worktree.
///
/// The attempt's worktree is the root a worker's relative paths are taken from
/// and the one place the reviewer is told to look, so a proof has to be inside
/// it. A path outside it — `/tmp/…`, another checkout, a home folder — is not
/// one the reviewer can open, and recording it would hand the reviewer a proof
/// it cannot check.
fn proof_paths(ctx: &Ctx, args: &ReportArgs) -> Result<Vec<String>, CliError> {
    if args.proofs.is_empty() {
        return Ok(Vec::new());
    }
    let root = proof_root(ctx, args)?;
    for proof in &args.proofs {
        let path = Path::new(proof);
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        };
        if !inside(&root, &absolute) {
            return Err(CliError::Invalid(anyhow!(
                "refusing to record the proof {proof:?}: it is not inside the task's worktree {}\n\
                 leave the artifact in the worktree and pass its path from there (e.g. \
                 `--proof .shprd/proof/tests.txt`), because that is the folder the reviewer is given",
                root.display()
            )));
        }
        if is_tracked(&root, &absolute) {
            return Err(CliError::Invalid(anyhow!(
                "refusing to record the proof {proof:?}: it is a tracked file on the task's branch, \
                 and proof notes never live in the repository\n\
                 write the artifact under `.shprd/proof/` in the worktree (e.g. \
                 `--proof .shprd/proof/tests.txt`), which git ignores, and pass that path"
            )));
        }
        // Checked here rather than only where the packet is built: a review
        // that goes ahead without its proof is a review nobody can believe, and
        // the worker is the one who can still fix it.
        let meta = std::fs::metadata(&absolute).map_err(|err| {
            CliError::Invalid(anyhow!(
                "refusing to record the proof {proof:?}: it cannot be read ({err})\n\
                 the file has to exist in the worktree when you hand in"
            ))
        })?;
        if meta.is_dir() {
            return Err(CliError::Invalid(anyhow!(
                "refusing to record the proof {proof:?}: it is a folder, and a proof is one file"
            )));
        }
        if !shprd_core::event::is_proof_file(proof) {
            return Err(CliError::Invalid(anyhow!(
                "refusing to record the proof {proof:?}: a proof is an image or a text file \
                 (png, jpg, gif, webp, svg, txt, log, md, diff, json), and this is neither\n\
                 name the artifact with one of those extensions, and never hand in a credential"
            )));
        }
        // The review packet copies only these; a proof it would drop is refused
        // here, where the worker can still rename it (NS20).
        let relative = resolve(&absolute)
            .strip_prefix(resolve(&root))
            .map(Path::to_path_buf)
            .unwrap_or_default();
        if !shprd_core::event::is_packet_proof(&relative) {
            return Err(CliError::Invalid(anyhow!(
                "refusing to record the proof {proof:?}: the review is given only an image \
                 (png, jpg, gif, webp) or a note (md, txt) under `.shprd/proof/` in the \
                 worktree, and would drop this one\n\
                 save it there with one of those extensions (a log or a diff as a .txt) and pass that path"
            )));
        }
        if meta.len() > shprd_core::event::PROOF_MAX_BYTES {
            return Err(CliError::Invalid(anyhow!(
                "refusing to record the proof {proof:?}: it weighs {} and a proof may weigh at \
                 most {}\n\
                 downscale the screenshot (a full-window retina one is often 3 to 8 MB) and pass \
                 the smaller copy — the reviewer reads the copy, never yours",
                shprd_git::janitor::human_size(meta.len()),
                shprd_git::janitor::human_size(shprd_core::event::PROOF_MAX_BYTES)
            )));
        }
    }
    Ok(args.proofs.clone())
}

/// Whether git tracks `path` in the worktree at `root`. A directory that is not
/// a git checkout tracks nothing; a git that cannot be run counts as tracked.
fn is_tracked(root: &Path, path: &Path) -> bool {
    shprd_core::spawn::output_timeout(
        std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["ls-files", "--error-unmatch", "--"])
            .arg(path),
        std::time::Duration::from_secs(30),
    )
    .map(|out| out.status.success())
    // git itself could not run: fail closed rather than accept a tracked proof.
    .unwrap_or(true)
}

/// The worktree the hand-in's proofs are read from.
///
/// It is the attempt's own worktree as the log recorded it, which is the folder
/// the reviewer's packet names. A log that cannot say — or a report recorded
/// without a worktree, as the record-only paths do — falls back to the
/// repository root, so a plain directory still checks its proofs against the
/// root a worker runs in.
fn proof_root(ctx: &Ctx, args: &ReportArgs) -> Result<std::path::PathBuf, CliError> {
    let state = ctx.state()?;
    Ok(state
        .tasks
        .get(&args.task)
        .and_then(|task| task.attempts.iter().find(|one| one.n == args.attempt))
        .map(|attempt| std::path::PathBuf::from(&attempt.worktree))
        .filter(|worktree| !worktree.as_os_str().is_empty() && worktree.is_dir())
        .unwrap_or_else(|| ctx.root.clone()))
}

/// Whether `path` is `root` or inside it, once both are resolved.
///
/// Both sides are resolved through any symlink that exists, so a home reached
/// by one — macOS keeps `/var` as a link to `/private/var`, and a worktree can
/// be reached either way — cannot make a file look like it is outside the
/// worktree it is in. A proof file the worker has not written yet still
/// resolves: its deepest existing ancestor is, and the rest is appended.
fn inside(root: &Path, path: &Path) -> bool {
    let root = resolve(root);
    let path = resolve(path);
    path.starts_with(&root)
}

/// `path` with every symlink that leads to it resolved and the components that
/// do not exist yet appended as written.
fn resolve(path: &Path) -> std::path::PathBuf {
    let normal = lexical_normal(path);
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut here = normal.clone();
    loop {
        if let Ok(resolved) = here.canonicalize() {
            let mut out = resolved;
            for part in missing.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (
            here.file_name().map(|name| name.to_os_string()),
            here.parent(),
        ) {
            (Some(name), Some(parent)) => {
                missing.push(name);
                here = parent.to_path_buf();
            }
            _ => return normal,
        }
    }
}

/// `path` with its `.` and `..` components resolved, for a file that is not
/// there yet.
fn lexical_normal(path: &Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Parses one `--check` value.
///
/// A value starting with `{` is a JSON [`CheckReport`], which is how a command
/// containing `|` is written. Everything else is `GATE|COMMAND|EXIT[|OUTPUT]`:
/// the four fields are split on the first three `|`s, so the output tail may
/// contain them. `EXIT` is the exit code, or `none` when a timeout killed the
/// command. Either way the output is capped to the last lines before it reaches
/// the log.
fn parse_check(spec: &str) -> Result<CheckReport, CliError> {
    if spec.trim_start().starts_with('{') {
        let mut check: CheckReport = serde_json::from_str(spec)
            .map_err(|err| CliError::other(anyhow!("--check is not a check object: {err}")))?;
        check.output_tail = output_tail(&check.output_tail);
        return Ok(check);
    }
    let parts: Vec<&str> = spec.splitn(4, '|').collect();
    let (Some(gate), Some(command), Some(exit)) = (parts.first(), parts.get(1), parts.get(2))
    else {
        return Err(bad_check(spec));
    };
    let gate = gate.trim();
    let command = command.trim();
    if gate.is_empty() || command.is_empty() {
        return Err(bad_check(spec));
    }
    let exit_code = match exit.trim() {
        "none" | "timeout" => None,
        raw => Some(raw.parse::<i32>().map_err(|_| bad_check(spec))?),
    };
    let output_tail = parts
        .get(3)
        .map(|text| output_tail(text))
        .unwrap_or_default();
    Ok(CheckReport {
        gate: gate.to_string(),
        command: command.to_string(),
        exit_code,
        output_tail,
        pre_existing: None,
    })
}

/// The error a malformed `--check` value gets.
fn bad_check(spec: &str) -> CliError {
    CliError::other(anyhow!(
        "--check needs GATE|COMMAND|EXIT[|OUTPUT] (exit is a number, or `none` for a timeout), got {spec:?}"
    ))
}

/// Records a gate result, reading its findings from a JSON file when given.
fn gate(ctx: &Ctx, args: &GateArgs) -> Result<(), CliError> {
    let findings = match &args.findings {
        Some(path) => read_findings(path)?,
        None => Vec::new(),
    };
    let kind = match args.outcome {
        GateOutcome::Pass => EventKind::GatePassed {
            task: args.task.clone(),
            attempt: args.attempt,
            gate: args.gate.clone(),
            findings,
            source: None,
        },
        GateOutcome::Fail => EventKind::GateFailed {
            task: args.task.clone(),
            attempt: args.attempt,
            gate: args.gate.clone(),
            findings,
            source: None,
        },
    };
    let event = ctx.commit(kind)?;
    emit(ctx, &event)
}

/// Reads a JSON array of findings.
fn read_findings(path: &std::path::Path) -> Result<Vec<Finding>, CliError> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading findings from {}", path.display()))
        .map_err(CliError::other)?;
    serde_json::from_str(&text)
        .with_context(|| format!("parsing findings in {}", path.display()))
        .map_err(CliError::other)
}

/// Records an escalation to a human.
fn escalate(ctx: &Ctx, args: &EscalateArgs) -> Result<(), CliError> {
    let task = args.task.clone().filter(|task| !task.trim().is_empty());
    let kind = EventKind::Escalated {
        task,
        body: args.body.clone(),
        default_action: args.default_action.clone(),
    };
    let event = ctx.commit(kind)?;
    emit(ctx, &event)
}

/// Records a human overriding a rule for one task, or run-wide.
///
/// The hidden `agent override` alias of `shprd override`: it is the same verb,
/// so it asks the same question. The rule refuses it from anything but a
/// human either way.
fn override_rule(ctx: &Ctx, args: &OverrideArgs) -> Result<(), CliError> {
    crate::cmd::override_rule::override_verb(ctx, args)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{
        Actor, NoteSend, acts_as_orchestrator, deliver_notes_with, has_unrecorded_work,
        overlap_warning, parse_check, scope_warnings,
    };

    /// Checks that ran out of disk are run again once space is back, and a
    /// check that fails for a code reason is never run again.
    #[test]
    fn checks_that_ran_out_of_disk_are_retried_after_space_returns() {
        use super::{CheckReport, run_checks_retrying};
        use std::cell::Cell;
        let report = |exit: i32, tail: &str| CheckReport {
            gate: String::from("check"),
            command: String::from("cargo test"),
            exit_code: Some(exit),
            output_tail: tail.to_string(),
            pre_existing: None,
        };
        let runs = Cell::new(0);
        let ran = run_checks_retrying(
            || {
                runs.set(runs.get() + 1);
                if runs.get() == 1 {
                    vec![report(1, "error: No space left on device (os error 28)")]
                } else {
                    vec![report(0, "")]
                }
            },
            || true,
        );
        assert_eq!(runs.get(), 2);
        assert_eq!(ran[0].exit_code, Some(0));
        let runs = Cell::new(0);
        let ran = run_checks_retrying(
            || {
                runs.set(runs.get() + 1);
                vec![report(101, "assertion failed")]
            },
            || true,
        );
        assert_eq!(runs.get(), 1, "a code failure is not retried");
        assert_eq!(ran[0].exit_code, Some(101));
        // Space that never comes back leaves the failure as it was.
        let runs = Cell::new(0);
        run_checks_retrying(
            || {
                runs.set(runs.get() + 1);
                vec![report(1, "No space left on device")]
            },
            || false,
        );
        assert_eq!(runs.get(), 1);
    }

    /// SHP-3: the coordinator (an agent with no task) acts as the orchestrator
    /// for spawn; a worker (it has a task) and a verb outside the coordinator's
    /// set do not.
    #[test]
    fn only_a_taskless_agent_acts_as_the_orchestrator_for_a_coordinator_verb() {
        use crate::cli::{AgentCommand, SpawnArgs};
        use std::ffi::OsStr;
        let spawn = AgentCommand::Spawn(SpawnArgs {
            task: "T1".into(),
            agent: None,
            effort: None,
            record_only: false,
            attempt: None,
            worktree: None,
            branch: None,
        });
        let agent = Actor::Agent {
            id: "claude".to_string(),
        };
        assert!(acts_as_orchestrator(&spawn, &agent, None));
        assert!(acts_as_orchestrator(&spawn, &agent, Some(OsStr::new(""))));
        assert!(!acts_as_orchestrator(
            &spawn,
            &agent,
            Some(OsStr::new("T1"))
        ));
        assert!(!acts_as_orchestrator(&spawn, &Actor::Human, None));
    }

    #[test]
    fn an_untracked_new_file_counts_as_unrecorded_work_but_an_ignored_one_does_not() {
        let dir = tempfile::tempdir().expect("temp dir");
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .expect("git");
            assert!(out.status.success(), "{args:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(dir.path().join(".gitignore"), ".shprd/\n").unwrap();
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "init",
        ]);
        assert!(!has_unrecorded_work(dir.path()).unwrap());
        std::fs::create_dir_all(dir.path().join(".shprd/proof")).unwrap();
        std::fs::write(dir.path().join(".shprd/proof/a.png"), "x").unwrap();
        assert!(!has_unrecorded_work(dir.path()).unwrap(), "ignored proof");
        std::fs::write(dir.path().join("new.rs"), "fn main() {}").unwrap();
        assert!(has_unrecorded_work(dir.path()).unwrap(), "never-added file");
        // git failing is an error, never "clean"
        let bare = tempfile::tempdir().expect("temp dir");
        assert!(
            has_unrecorded_work(bare.path()).is_err(),
            "a git failure is not clean"
        );
    }

    #[test]
    fn overlapping_paths_without_a_dependency_warn_once() {
        use shprd_core::event::{Actor, Event, EventKind};
        use shprd_core::state::RunState;
        let added = |seq: u64, id: &str, scope: &str| Event {
            seq,
            at_ms: seq,
            actor: Actor::Human,
            kind: EventKind::TaskAdded {
                task: id.to_string(),
                title: id.to_string(),
                scope: vec![scope.to_string()],
                acceptance: vec!["works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
        };
        let started = Event {
            seq: 1,
            at_ms: 1,
            actor: Actor::Human,
            kind: EventKind::RunStarted {
                run_id: "r".to_string(),
                repo: "/repo".to_string(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m1".to_string(),
            },
        };
        let state = RunState::fold(&[started, added(2, "a", "crates/core"), added(3, "b", "docs")])
            .unwrap();
        let scope = vec!["crates/core/src/x.rs".to_string()];
        let line = overlap_warning(&state, "c", &scope, &[]).unwrap();
        assert!(line.contains("c shares paths with a"), "{line}");
        assert!(!line.contains('\n'), "one line: {line}");
        assert_eq!(
            overlap_warning(&state, "c", &scope, &["a".to_string()]),
            None
        );
        assert_eq!(
            overlap_warning(&state, "c", &["web".to_string()], &[]),
            None
        );
    }

    #[test]
    fn a_scope_that_matches_nothing_warns_with_the_nearest_path() {
        let dir = std::env::temp_dir().join(format!("shprd-scope-warn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("client/src/components")).unwrap();
        std::fs::write(dir.join("client/src/components/icons.tsx"), "").unwrap();
        let scope = vec![
            "client/src/components/icons".to_string(),
            "client/src/components".to_string(),
        ];
        let warnings = scope_warnings(&dir, &scope);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("icons.tsx"), "{warnings:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_send_stays_pending_then_delivers_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let notes = shprd_core::ask::WorkerNotes::for_repo(dir.path());
        notes.queue("T1", "widened").expect("queue");
        let mut sends = 0;
        let mut script = vec![NoteSend::Failed, NoteSend::Sent].into_iter();
        for _ in 0..3 {
            let pending = notes.pending();
            deliver_notes_with(&notes, &pending, |_| {
                sends += 1;
                script.next().expect("no third send")
            });
        }
        assert_eq!(sends, 2, "one failure, one delivery, then nothing pending");
        assert!(notes.pending().is_empty());
        let settled: Vec<_> = std::fs::read_dir(dir.path().join(".shprd/worker-notes/T1"))
            .expect("dir")
            .flatten()
            .map(|e| {
                e.path()
                    .extension()
                    .and_then(|x| x.to_str())
                    .unwrap_or("")
                    .to_string()
            })
            .collect();
        assert_eq!(settled, ["sent"]);
    }

    #[test]
    fn no_live_worker_skips_the_note() {
        let dir = tempfile::tempdir().expect("temp dir");
        let notes = shprd_core::ask::WorkerNotes::for_repo(dir.path());
        notes.queue("T1", "widened").expect("queue");
        let pending = notes.pending();
        let told = deliver_notes_with(&notes, &pending, |_| NoteSend::NoWorker);
        assert!(told.is_empty());
        assert!(notes.pending().is_empty());
        let settled: Vec<_> = std::fs::read_dir(dir.path().join(".shprd/worker-notes/T1"))
            .expect("dir")
            .flatten()
            .map(|e| {
                e.path()
                    .extension()
                    .and_then(|x| x.to_str())
                    .unwrap_or("")
                    .to_string()
            })
            .collect();
        assert_eq!(settled, ["skipped"]);
    }

    #[test]
    fn a_note_that_keeps_failing_gives_up_and_names_the_task() {
        let dir = tempfile::tempdir().expect("temp dir");
        let notes = shprd_core::ask::WorkerNotes::for_repo(dir.path());
        notes.queue("T1", "widened").expect("queue");
        let mut told = Vec::new();
        for _ in 0..super::NOTE_SEND_CAP {
            let pending = notes.pending();
            told = deliver_notes_with(&notes, &pending, |_| NoteSend::Failed);
        }
        assert_eq!(told, ["T1"]);
        assert!(notes.pending().is_empty());
    }

    #[test]
    fn a_pre_existing_failure_keeps_its_real_exit_code_and_is_labelled() {
        use super::{CheckReport, label_pre_existing};
        use shprd_core::baseline::{BaselineEntry, Baselines, Fingerprint};
        let base = Baselines {
            entries: vec![BaselineEntry {
                command: "npm run lint".into(),
                passed: false,
                exit_code: Some(1),
                fingerprint: Fingerprint {
                    errors: Some(62),
                    files: vec![],
                },
                base_sha: "abcdef123456".into(),
            }],
            ..Default::default()
        };
        let failing = |tail: &str| CheckReport {
            gate: "lint".into(),
            command: "npm run lint".into(),
            exit_code: Some(1),
            output_tail: tail.into(),
            pre_existing: None,
        };
        let same = label_pre_existing(&base, vec![failing("62 errors")]);
        assert_eq!(same[0].exit_code, Some(1), "the true exit code stays");
        assert_eq!(same[0].output_tail, "62 errors");
        assert!(
            same[0]
                .pre_existing
                .as_deref()
                .is_some_and(|l| l.starts_with("pre-existing on base"))
        );
        let worse = label_pre_existing(&base, vec![failing("70 errors")]);
        assert!(worse[0].pre_existing.is_none());
        let none = label_pre_existing(&Baselines::default(), vec![failing("62 errors")]);
        assert!(none[0].pre_existing.is_none());
    }

    #[test]
    fn a_stale_baseline_explains_itself_on_a_new_gate_command_too() {
        use super::{CheckReport, label_pre_existing};
        use shprd_core::baseline::{Baselines, STALE_NOTE};
        let stale = Baselines {
            stale: true,
            ..Default::default()
        };
        let new_gate = CheckReport {
            gate: "extra".into(),
            command: "brand new gate".into(),
            exit_code: Some(1),
            output_tail: "boom".into(),
            pre_existing: None,
        };
        let out = label_pre_existing(&stale, vec![new_gate]);
        assert!(out[0].output_tail.contains(STALE_NOTE));
        assert!(out[0].pre_existing.is_none());
    }

    #[test]
    fn a_check_spec_carries_its_gate_command_and_exit_code() {
        let check = match parse_check("format|cargo fmt --all --check|0") {
            Ok(check) => check,
            Err(err) => panic!("a plain check must parse: {err}"),
        };
        assert_eq!(check.gate, "format");
        assert_eq!(check.command, "cargo fmt --all --check");
        assert_eq!(check.exit_code, Some(0));
        assert_eq!(check.output_tail, "");
    }

    #[test]
    fn a_check_spec_keeps_the_output_tail_capped() {
        let mut output = String::new();
        for line in 1..=30 {
            output.push_str(&format!("line {line}\n"));
        }
        let spec = format!("tests|cargo test|101|{output}");
        let check = match parse_check(&spec) {
            Ok(check) => check,
            Err(err) => panic!("a check with output must parse: {err}"),
        };
        assert_eq!(check.exit_code, Some(101));
        assert_eq!(check.output_tail.lines().count(), 20);
        assert!(check.output_tail.ends_with("line 30"));
    }

    #[test]
    fn a_timed_out_check_has_no_exit_code() {
        let check = match parse_check("tests|cargo test|none|timed out") {
            Ok(check) => check,
            Err(err) => panic!("a timeout must parse: {err}"),
        };
        assert_eq!(check.exit_code, None);
        assert_eq!(check.output_tail, "timed out");
    }

    #[test]
    fn a_check_may_be_a_json_object_for_a_command_with_a_pipe() {
        let spec = r#"{"gate":"tests","command":"cargo test --workspace | tail -20","exit_code":0,"output_tail":"ok"}"#;
        let check = match parse_check(spec) {
            Ok(check) => check,
            Err(err) => panic!("a JSON check must parse: {err}"),
        };
        assert_eq!(check.gate, "tests");
        assert_eq!(check.command, "cargo test --workspace | tail -20");
        assert_eq!(check.exit_code, Some(0));
        assert_eq!(check.output_tail, "ok");
        assert!(
            parse_check(r#"{"gate":"tests","command":"cargo test","exit_code":"0"}"#).is_err(),
            "a malformed object is refused"
        );
    }

    #[test]
    fn a_malformed_check_spec_is_an_error() {
        for spec in [
            "",
            "format",
            "format|cargo fmt",
            "|cargo fmt|0",
            "format|  |0",
        ] {
            assert!(parse_check(spec).is_err(), "{spec:?} must be refused");
        }
    }
}
