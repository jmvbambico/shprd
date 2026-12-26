//! Handing a landing clash back to the attempt's own worker.
//!
//! A reviewed task whose branch clashes with the base at landing is better
//! fixed by the agent that wrote it, which still has the work in its head, than
//! by a fresh attempt that reads the diff cold. The engine asks this module to
//! reach that worker: first the session still open in its pane, then, when the
//! pane is gone, the same program resumed on the session it left in the
//! worktree. When neither can be reached the caller starts a fresh attempt, as
//! it always did, and says so.
//!
//! The message itself (the files in conflict, the commits that landed in
//! between) is the engine's to compose; this module only delivers it, so it
//! works the same for every repository and every worker program: a program is
//! resumed through its own `launch.resume_args`.

use std::path::Path;

use shprd_agents::transcript::Transcript;
use shprd_core::event::Actor;
use shprd_core::state::Task;
use shprd_git::worktree::Worktree;
use shprd_mux::{AgentState, Host};

use crate::cmd::spawn::{self, Launching, Pick, Resume, SpawnEnv};
use crate::ctx::{CliError, Ctx};

/// Delivers `message` to `task`'s worker, and answers how it was reached.
///
/// `Err` is the reason no session could be reached; it is not a failure of the
/// task, only of this way of fixing the clash.
pub fn deliver(
    mux: &dyn Host,
    repo: &Path,
    home: &Path,
    actor: &Actor,
    task: &str,
    message: &str,
) -> Result<String, String> {
    let ctx = Ctx::new(repo.to_path_buf(), actor.clone(), false, true);
    deliver_with(mux, home, &ctx, task, message, |ctx| {
        spawn::build_env(ctx, Some(home)).map_err(|err| err.to_string())
    })
}

/// [`deliver`] with the spawn environment a resume launches in supplied by
/// `env_of`, which is only asked for when no open session took the message.
pub(crate) fn deliver_with<'a>(
    mux: &dyn Host,
    home: &Path,
    ctx: &'a Ctx,
    task: &str,
    message: &str,
    env_of: impl FnOnce(&'a Ctx) -> Result<SpawnEnv<'a>, String>,
) -> Result<String, String> {
    let program = attempt_program(ctx, task)?;
    // The open session is the first choice; a resumed one is the second.
    match open_session(mux, home, ctx, task, message) {
        Ok(()) => Ok(String::from("typed into its open session")),
        Err(why) => env_of(ctx)
            .and_then(|env| resume(mux, &env, ctx, task, message))
            .map(|()| format!("resumed its {program} session"))
            .map_err(|resumed| format!("{why}; {resumed}")),
    }
}

/// The program of the task's newest attempt, for the words of the log.
fn attempt_program(ctx: &Ctx, task: &str) -> Result<String, String> {
    let state = ctx.state().map_err(|err| err.to_string())?;
    state
        .tasks
        .get(task)
        .and_then(|found| found.latest_attempt())
        .map(|attempt| attempt.agent.clone())
        .ok_or_else(|| format!("task {task:?} has no attempt"))
}

/// Types the message into the worker's pane when its program is still there and
/// can take a turn. `Err` says why it cannot.
fn open_session(
    mux: &dyn Host,
    home: &Path,
    ctx: &Ctx,
    task: &str,
    message: &str,
) -> Result<(), String> {
    let pane = spawn::task_pane(mux, home, ctx, task).map_err(|err| err.to_string())?;
    // A pane whose program ended is a terminal, not a session.
    if matches!(mux.exit_of(&pane), Ok(Some(_))) {
        return Err(String::from("its session has ended"));
    }
    match mux.agent_state(&pane) {
        Ok(AgentState::Working | AgentState::Idle | AgentState::Unknown) => {}
        // Typing at a permission prompt would answer it.
        Ok(AgentState::Blocked) => {
            return Err(String::from("its session is waiting on a prompt"));
        }
        Ok(AgentState::Done) => return Err(String::from("its session has ended")),
        Err(err) => return Err(format!("its session could not be read: {err}")),
    }
    mux.write(&pane, message, true)
        .map_err(|err| format!("its session did not take the message: {err}"))
}

/// Starts the worker's program again on the session it left in the worktree,
/// and hands it the message as its first turn.
fn resume(
    mux: &dyn Host,
    env: &SpawnEnv<'_>,
    ctx: &Ctx,
    task: &str,
    message: &str,
) -> Result<(), String> {
    let state = ctx.state().map_err(|err| err.to_string())?;
    let found = spawn::task_of(&state, task).map_err(|err| err.to_string())?;
    let (pick, session, worktree, attempt) = plan(env, found)?;
    let program =
        spawn::program_of(env.programs.as_slice(), &pick.agent).map_err(|err| err.to_string())?;
    let (applied, effort) = spawn::worker_launch(env, &program.spec, &pick);
    // The system prompt a resumed program is given again is the brief the
    // attempt was started with.
    let brief_path = spawn::brief_path(&env.briefs_dir, &env.run, task, attempt);
    let brief = std::fs::read_to_string(&brief_path)
        .map_err(|err| format!("the brief {} cannot be read: {err}", brief_path.display()))?;
    let space = spawn::agent_space(mux, env).map_err(|err| err.to_string())?;
    // The pane that held the worker is a finished terminal: its tab goes, so the
    // resumed one is the only worker the record names.
    let _ = spawn::close_worker(mux, &env.briefs_dir, &env.run, task);
    let continuing = Worktree {
        path: worktree.clone(),
        branch: found
            .latest_attempt()
            .map(|attempt| attempt.branch.clone())
            .unwrap_or_default(),
        base_sha: shprd_git::git::Git::new(&worktree)
            .head_sha()
            .map_err(|err| err.to_string())?,
    };
    let record = spawn::tab_path(&env.briefs_dir, &env.run, task, attempt);
    let (_, _, ready) = spawn::open_agent(
        mux,
        env,
        &space,
        &Launching {
            pick: &pick,
            applied: &applied,
            task,
            effort: effort.as_deref(),
            brief: &brief,
            brief_path: &brief_path,
            worktree: &continuing,
            tab_record: Some(&record),
            start_lock: None,
            resume: Some(Resume {
                session: &session,
                message,
            }),
        },
    )
    .map_err(|err: CliError| format!("resuming the session failed: {err}"))?;
    spawn::write_spawn_record(
        &spawn::spawn_record_path(&env.briefs_dir, &env.run, task, attempt),
        &pick,
        ready,
    );
    Ok(())
}

/// What a resume needs, or why the program cannot be resumed: the pick, the
/// session to pick up, the worktree and the attempt's number.
fn plan(
    env: &SpawnEnv<'_>,
    task: &Task,
) -> Result<(Pick, String, std::path::PathBuf, u32), String> {
    let attempt = task
        .latest_attempt()
        .ok_or_else(|| format!("task {:?} has no attempt", task.id))?;
    let program = spawn::program_of(env.programs.as_slice(), &attempt.agent)
        .map_err(|err| err.to_string())?;
    if program.spec.launch.resume_args.is_none() {
        return Err(format!("{} cannot resume a session", attempt.agent));
    }
    let worktree = std::path::PathBuf::from(&attempt.worktree);
    if !worktree.exists() {
        return Err(String::from("its worktree is gone"));
    }
    let session = Transcript::locate_in(&program.spec.transcript, &env.transcript_roots, &worktree)
        .map(|found| found.session().to_string())
        .ok_or_else(|| format!("{} left no session to resume", attempt.agent))?;
    let pick = Pick {
        agent: attempt.agent.clone(),
        model: attempt.model.clone(),
        launch: program.spec.launch.clone(),
        blocking_prompts: program.spec.blocking_prompts.clone(),
        ready_lines: program.spec.ready.screen.clone(),
        own_status: !program.spec.status.needs_the_host(),
        status_words: program.spec.status.words(),
    };
    Ok((pick, session, worktree, attempt.n))
}
