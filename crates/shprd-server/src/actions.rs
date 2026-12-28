//! What `POST /api/action` does, in one place.
//!
//! The handlers parse one [`Action`] and hand it here; every arm goes through
//! the same functions the CLI writes with — [`crate::ledger::commit`] checks the
//! transition rules and appends under the log's lock, `shprd_core::event::status_line`
//! caps a progress line exactly as `shprd task status` does, and the fold is
//! `RunState::fold` — so a web client can never write a state the CLI would
//! refuse, and no verb is implemented twice. After a write the binary's own
//! [`crate::service::AfterWrite`] step runs (the CLI's dagr projection), so the
//! two write paths also leave the same files behind.
//!
//! Three of the verbs are not an event alone: starting an attempt, starting
//! another one and stopping an agent are the binary's spawn path and the host's
//! close, passed in as an [`Engine`], and the stop also appends the
//! [`EventKind::TaskStopped`] the fold needs to know the attempt has no agent
//! any more. A service without an engine refuses them, which is what a test that
//! only drives the router sees.

use std::path::Path;

use shprd_core::config::MergePolicy;
use shprd_core::event::{Actor, Event, EventKind, ResourceAction, ResourceKind, status_line};
use shprd_core::log::{Clock, SystemClock};
use shprd_core::state::Task;
use shprd_git::git::Git;

use crate::dto::{Action, ActionReply, AskDto, AskListDto, AskReply, TaskDto};
use crate::engine::Engine;
use crate::error::ApiReject;
use crate::hub::Hub;
use crate::ledger::{self, CommitError, ReadError};
use crate::service::AfterWrite;
use crate::snapshot;

/// Everything one action runs against.
///
/// It is a struct rather than seven arguments because every arm needs the same
/// seven, and an arm that forgot one would be a verb that quietly wrote less
/// than the CLI does.
pub(crate) struct Context<'a> {
    /// The repository whose run log is written.
    pub(crate) repo: &'a Path,
    /// Who the action acts as: the person who started the service.
    pub(crate) actor: &'a Actor,
    /// The service's change counter, so a write wakes every waiting client.
    pub(crate) hub: &'a Hub,
    /// The binary's step after a write, when it supplied one.
    pub(crate) after_write: Option<&'a AfterWrite>,
    /// The binary's spawn and close, when this service has a host.
    pub(crate) engine: Option<&'a Engine>,
    /// The merge policy this service resolved from the settings, when it could.
    ///
    /// `None` means "not known here": the service was started without a home
    /// directory, so accepting is left to the rules alone rather than refused
    /// for a reason nobody could check.
    pub(crate) merge: Option<MergePolicy>,
    /// The prefix of auto-assigned task ids; empty derives it from the repository's name.
    pub(crate) id_prefix: String,
    /// The home the settings are read from, for the protected paths the person named.
    pub(crate) home: Option<&'a Path>,
}

/// Runs one action against a repository's log.
///
/// It blocks (a fold and an fsync), so callers run it on a blocking thread.
pub(crate) fn run(ctx: &Context<'_>, action: Action) -> Result<ActionReply, ApiReject> {
    match action {
        Action::TaskAdd {
            task,
            title,
            scope,
            acceptance,
            tags,
            skills,
            deps,
            start,
            mode,
        } => {
            ensure_run(ctx)?;
            let kind = EventKind::TaskAdded {
                task: task.clone().unwrap_or_default(),
                title,
                scope,
                acceptance,
                tags,
                skills,
                deps,
            };
            // Without a `task` the id is the next free `<PREFIX>-<n>`, picked under the
            // log's lock so two adders at once never share one.
            let event = ledger::commit_task_added(
                ctx.repo,
                ctx.actor,
                task,
                &ctx.id_prefix,
                kind,
                !start,
                mode.into(),
            )
            .map_err(commit_error)?;
            published(ctx, &event)
        }
        Action::TaskStatus {
            task,
            msg,
            progress,
        } => {
            if msg.trim().is_empty() {
                return Err(ApiReject::bad_request(
                    "a task.status action needs a non-empty \"msg\"",
                ));
            }
            if let Some(progress) = progress
                && progress > 100
            {
                return Err(ApiReject::bad_request(format!(
                    "progress is a percentage from 0 to 100, not {progress}"
                )));
            }
            let kind = EventKind::TaskStatus {
                task,
                message: status_line(&msg),
                progress,
            };
            commit(ctx, kind)
        }
        Action::TaskStart { task } => spawn(ctx, &task, "start"),
        Action::TaskRetry { task } => spawn(ctx, &task, "retry"),
        Action::TaskStop { task } => stop(ctx, &task),
        Action::TaskReopen { task } => reopen(ctx, &task),
        Action::TaskDrop { task, reason } => {
            let kind = EventKind::TaskDropped { task, reason };
            commit(ctx, kind)
        }
        Action::TaskDropMany { tasks, reason } => drop_many(ctx, tasks, reason),
        Action::TaskAccept { task } => accept(ctx, &task),
        Action::TaskResendBrief { task } => resend_brief(ctx, &task),
        Action::TaskReviewAgain { task } => review_again(ctx, &task),
        Action::NeedDismiss { seq } => commit(ctx, EventKind::NeedDismissed { need: seq }),
        Action::TaskOverride { task, reason } => {
            // Name the attempt and the failed gate the override accepts (S42),
            // so it cannot be read as covering a later attempt's failure.
            let (attempt, gate) = ledger::load(ctx.repo)
                .ok()
                .and_then(|(state, _)| {
                    let found = state.tasks.get(&task)?;
                    let latest = found.latest_attempt()?;
                    let gate = latest
                        .gates
                        .iter()
                        .rfind(|gate| !gate.passed)
                        .map(|gate| gate.gate.clone());
                    Some((Some(latest.n), gate))
                })
                .unwrap_or((None, None));
            let kind = EventKind::Override {
                task,
                rule: shprd_core::rules::INTEGRATE_AFTER_FAILED_GATE.to_string(),
                reason,
                attempt,
                gate,
            };
            commit(ctx, kind)
        }
        Action::AgentReadmit { agent, reason } => {
            let kind = EventKind::Available { agent, reason };
            commit(ctx, kind)
        }
        Action::RunStart { run_id } => start_run(ctx, run_id),
        Action::RunClose {} => close_run(ctx),
        Action::RunEnd { tasks } => end_run(ctx, tasks),
        Action::RunApprovePr { head } => approve_pr(ctx, &head),
        Action::RunPause {} => commit(ctx, EventKind::RunPaused),
        Action::RunResume {} => commit(ctx, EventKind::RunResumed),
        Action::RunSync {} => {
            run_a_verb(ctx, "sync")?;
            // The verb wrote its own event from its own process.
            let (state, _) = ledger::load(ctx.repo).map_err(read_error)?;
            ctx.hub.publish(state.last_seq);
            Ok(ActionReply {
                ok: true,
                seq: state.last_seq,
                task: None,
                dropped: Vec::new(),
                skipped: Vec::new(),
            })
        }
    }
}

/// What a run-ending verb answers with: the log's tip after it ran.
fn ended_reply(ctx: &Context<'_>) -> Result<ActionReply, ApiReject> {
    let (state, _) = ledger::load(ctx.repo).map_err(read_error)?;
    ctx.hub.publish(state.last_seq);
    Ok(ActionReply {
        ok: true,
        seq: state.last_seq,
        task: None,
        dropped: Vec::new(),
        skipped: Vec::new(),
    })
}

/// Closes the run from the board, as the person's `shprd run close`.
///
/// The verb is the binary's own, so the board and the terminal share one check:
/// a run with unfinished work, or landed work no pull request carries, is
/// refused with the tasks named, and the click ends nothing.
fn close_run(ctx: &Context<'_>) -> Result<ActionReply, ApiReject> {
    let (state, _) = ledger::load(ctx.repo).map_err(read_error)?;
    if state.run.is_none() {
        return Err(ApiReject::refused("there is no open run to close"));
    }
    run_a_verb(ctx, "run close")?;
    ended_reply(ctx)
}

/// Approves and merges the run's integration pull request, as the person.
///
/// It is the person's alone: the action is destructive (a session needs a fresh
/// password) and over the bearer token carries the person's proof, there is no
/// verb for it, and the forge call runs as the person's own sign-in. What the
/// forge allows decides the rest, see [`crate::approve`].
fn approve_pr(ctx: &Context<'_>, head: &str) -> Result<ActionReply, ApiReject> {
    let (state, _) = ledger::load(ctx.repo).map_err(read_error)?;
    let pr = snapshot::integration_pr(&state)
        .ok_or_else(|| ApiReject::refused("the run has no integration pull request to approve"))?;
    let release = crate::release::settings(ctx.home, ctx.repo);
    let base = if release.target.is_empty() {
        pr.base
    } else {
        release.target.clone()
    };
    let gh_user = ctx
        .home
        .and_then(|home| shprd_core::settings::Loaded::read(home, Some(ctx.repo)).ok())
        .map(|loaded| loaded.resolve(None).tasks().gh_user)
        .unwrap_or_default();
    let forge = shprd_git::forge_cache::CachingForge::new(
        shprd_git::forge::GhForge::new(ctx.repo).with_user(&gh_user),
        shprd_git::forge_cache::shared_cache(ctx.repo),
    );
    crate::approve::approve_and_merge(&forge, &base, &pr.branch, head, &release)
        .map_err(ApiReject::refused)?;
    ended_reply(ctx)
}

/// Ends the run keeping its branches, on the person's confirm on the board.
///
/// The confirm names the tasks the run leaves; if the run's unfinished work is
/// no longer exactly those, nothing is ended and the person sees the new list
/// first. What runs is the person's `shprd run end --confirmed`, which still
/// refuses an agent's actor, so an agent cannot end a run by itself.
fn end_run(ctx: &Context<'_>, confirmed: Vec<String>) -> Result<ActionReply, ApiReject> {
    let (state, _) = ledger::load(ctx.repo).map_err(read_error)?;
    if state.run.is_none() {
        return Err(ApiReject::refused("there is no open run to end"));
    }
    let now: std::collections::BTreeSet<String> = shprd_core::rules::abandonable_tasks(&state)
        .into_iter()
        .collect();
    let named: std::collections::BTreeSet<String> = confirmed.into_iter().collect();
    if now != named {
        let list = |set: &std::collections::BTreeSet<String>| {
            set.iter().cloned().collect::<Vec<_>>().join(", ")
        };
        return Err(ApiReject::refused(format!(
            "the run's unfinished work changed since you confirmed ({}; now {}): look again \
             and confirm the new list",
            list(&named),
            list(&now)
        )));
    }
    run_a_verb(ctx, "run end --confirmed")?;
    ended_reply(ctx)
}

/// Starts a run from the board: the person's confirm, as a terminal's `shprd run start`.
///
/// The integration branch `integration/<run>` is cut from `tasks.release_target`
/// (the checked-out branch when none is set) and pushed by the binary's own
/// `run start --from`, which also records `run_started` as the person's: the
/// run's base and integration are both that new branch, as a run started by
/// hand is. A refused start leaves nothing behind.
fn start_run(ctx: &Context<'_>, run_id: Option<String>) -> Result<ActionReply, ApiReject> {
    let (folded, _) = ledger::load(ctx.repo).map_err(read_error)?;
    if let Some(run) = &folded.run {
        return Err(ApiReject::refused(format!(
            "run {} is already open in this repository; close it before starting another",
            run.run_id
        )));
    }
    let run_id = run_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| format!("r{}", SystemClock.now_ms() / 1000));
    // The verb is run as one command line, so a name with a space or a leading
    // dash is refused before it can be read as another argument.
    let plain = !run_id.starts_with(['-', '.'])
        && run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !plain {
        return Err(ApiReject::bad_request(format!(
            "{run_id:?} is not a run id: use letters, digits, '-', '_' or '.'"
        )));
    }
    let target = ctx
        .home
        .and_then(|home| shprd_core::settings::Loaded::read(home, Some(ctx.repo)).ok())
        .map(|loaded| loaded.resolve(None).tasks().release.target)
        .unwrap_or_default();
    let from = if target.trim().is_empty() {
        Git::new(ctx.repo)
            .current_branch()
            .ok()
            .flatten()
            .ok_or_else(|| {
                ApiReject::refused(
                    "no run can start yet: set a release target in Settings, or check out the \
                     branch the work is based on",
                )
            })?
    } else {
        let target = target.trim();
        // The release target comes from Settings and is put in the verb line like
        // the run id, so it is checked first: git's own ref-name rules.
        if let Some(why) = release_target_problem(target) {
            return Err(ApiReject::refused(format!(
                "the release target {target:?} cannot be used: {why}. Fix it in Settings."
            )));
        }
        target.to_string()
    };
    let integration = format!("integration/{run_id}");
    run_a_verb(
        ctx,
        &format!(
            "run start --run-id {run_id} --base {integration} --integration {integration} --from {from}"
        ),
    )?;
    let (state, _) = ledger::load(ctx.repo).map_err(read_error)?;
    ctx.hub.publish(state.last_seq);
    Ok(ActionReply {
        ok: true,
        seq: state.last_seq,
        task: None,
        dropped: Vec::new(),
        skipped: Vec::new(),
    })
}

/// Why `name` cannot be a release target branch, or `None` when it can.
///
/// Checked: a leading `-` or `.` (read as an option, or hidden), any whitespace
/// or control character, and what `git check-ref-format` rejects in a branch
/// name: `~ ^ : ? * [ \\`, `..`, `@{`, `//`, a trailing `/`, `.` or `.lock`, a
/// path part starting with `.`, and the name `@`. The binary checks nothing more
/// than git does, so a name that passes here and still fails is git's to refuse.
fn release_target_problem(name: &str) -> Option<&'static str> {
    if name.starts_with(['-', '.']) {
        return Some("it must not start with '-' or '.'");
    }
    if name.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Some("it must not contain spaces or control characters");
    }
    if name
        .chars()
        .any(|c| matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
    {
        return Some("it must not contain any of ~ ^ : ? * [ \\");
    }
    if name == "@"
        || name.contains("..")
        || name.contains("@{")
        || name.contains("//")
        || name.ends_with(['/', '.'])
        || name
            .split('/')
            .any(|part| part.starts_with('.') || part.ends_with(".lock"))
    {
        return Some("git does not accept that as a branch name");
    }
    None
}

/// Drops every task in `tasks` with one reason, skipping the ones the rules
/// refuse (already landed or dropped, or not on the board).
///
/// Each drop is its own event through [`commit`], so the log reads exactly as if
/// the person had dropped them one at a time. When none could be dropped the
/// whole action is refused with the first reason, so a button never reports
/// success for nothing.
fn drop_many(
    ctx: &Context<'_>,
    tasks: Vec<String>,
    reason: String,
) -> Result<ActionReply, ApiReject> {
    if tasks.is_empty() {
        return Err(ApiReject::bad_request(
            "a task.drop_many action needs at least one task",
        ));
    }
    if reason.trim().is_empty() {
        return Err(ApiReject::refused(
            "dropping tasks needs a reason: say why they are not wanted",
        ));
    }
    let mut dropped: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut seq = 0;
    let mut first_refusal: Option<ApiReject> = None;
    for task in tasks {
        if dropped.contains(&task)
            || skipped
                .iter()
                .any(|line| line.starts_with(&format!("{task}: ")))
        {
            continue;
        }
        let kind = EventKind::TaskDropped {
            task: task.clone(),
            reason: reason.clone(),
        };
        match commit(ctx, kind) {
            Ok(reply) => {
                seq = reply.seq;
                dropped.push(task);
            }
            Err(err) => {
                skipped.push(format!("{task}: {}", err.body.message));
                first_refusal.get_or_insert(err);
            }
        }
    }
    if dropped.is_empty() {
        return Err(first_refusal
            .unwrap_or_else(|| ApiReject::refused("none of those tasks could be dropped")));
    }
    Ok(ActionReply {
        ok: true,
        seq,
        task: None,
        dropped,
        skipped,
    })
}

/// Opens a run when the log has none, so the first task or the first chat
/// message in a fresh space needs no Start run press.
///
/// With a host it is the board's own Start run (`start_run`): the same base and
/// release target. Without one it writes the events [`default_run`] gives. A
/// repository that cannot hold a run (no commit, no branch) is refused in plain
/// words, with no command in them.
pub(crate) fn ensure_run(ctx: &Context<'_>) -> Result<(), ApiReject> {
    let (folded, _) = ledger::load(ctx.repo).map_err(read_error)?;
    if folded.run.is_some() {
        return Ok(());
    }
    if ctx.engine.is_some() {
        if let Some(why) = base_problem(ctx.repo) {
            return Err(ApiReject::refused(why));
        }
        return start_run(ctx, None).map(|_| ());
    }
    for event in default_run(ctx.repo).map_err(ApiReject::refused)? {
        commit(ctx, event)?;
    }
    Ok(())
}

/// Opens the space's run for the first chat message to its coordinator, when
/// none is open.
///
/// A refusal is also put on the board as a notice, so the person reads why no
/// run opened where they look next, not only in the chat.
///
/// With a host the start runs the binary's `run start`, which records the
/// base's gate baseline before it returns (tens of seconds). A chat send must
/// never wait for that, so the cheap checks (a run already open, a repository
/// that cannot hold one) answer here and the start itself runs on its own
/// thread; its refusal lands on the board as a notice. Without a host the
/// start is only ledger writes and stays inline.
pub(crate) fn open_run_for_chat(state: &crate::api::AppState) -> Result<(), ApiReject> {
    if state.engine.is_none() {
        return open_run_now(state);
    }
    let (folded, _) = ledger::load(&state.repo).map_err(read_error)?;
    if folded.run.is_some() {
        return Ok(());
    }
    if let Some(why) = base_problem(&state.repo) {
        let refused = ApiReject::refused(why);
        notice_refusal(state, &refused);
        return Err(refused);
    }
    let state = state.clone();
    std::thread::spawn(move || {
        // The failure is already a board notice; nobody waits on the result.
        let _ = open_run_now(&state);
    });
    Ok(())
}

/// [`ensure_run`] for the chat, with its refusal put on the board.
fn open_run_now(state: &crate::api::AppState) -> Result<(), ApiReject> {
    let ctx = Context {
        repo: &state.repo,
        actor: &state.actor,
        hub: &state.hub,
        after_write: state.after_write.as_ref(),
        engine: state.engine.as_ref(),
        merge: None,
        id_prefix: String::new(),
        home: state.home.as_deref(),
    };
    let result = ensure_run(&ctx);
    if let Err(err) = &result {
        notice_refusal(state, err);
    }
    result
}

/// Puts a refused run start on the board as an escalation.
fn notice_refusal(state: &crate::api::AppState, err: &ApiReject) {
    let kind = EventKind::Escalated {
        task: None,
        body: err.body.message.clone(),
        default_action: "none".to_string(),
    };
    if let Ok(event) = ledger::commit(&state.repo, &state.actor, kind) {
        state.hub.publish(event.seq);
    }
}

/// Why a repository cannot hold a run (it has no checked-out branch with a
/// commit), or `None` when it can or is not a git repository at all.
fn base_problem(repo: &Path) -> Option<String> {
    let git = Git::new(repo);
    if git.run(&["rev-parse", "--git-dir"]).is_err() {
        return None;
    }
    match git.current_branch() {
        Ok(Some(branch)) if git.rev_parse(&branch).is_ok() => None,
        _ => Some(
            "no run can start yet: the repository has no checked-out branch \
             with a commit to base the work on"
                .to_string(),
        ),
    }
}

/// The events that start a run with the defaults a person would type: the base
/// is the branch the repository has checked out, the integration branch is
/// `integration/<run id>` and is cut from the base when it does not exist, and
/// the run id is the start time. A directory that is not a git repository gets
/// a log-only run (the same as `shprd run start` there). A detached HEAD or a
/// repository with no commit has no base to name, so it is refused in plain
/// words.
///
/// The integration branch is created here, before the events are written; the
/// caller appends the returned events in order. Both the service's first task
/// and the CLI's `agent task add` start a run through this, so the coordinator
/// (which adds tasks with the CLI) never meets "no run has started".
pub fn default_run(repo: &Path) -> Result<Vec<EventKind>, String> {
    let git = Git::new(repo);
    let in_repo = git.run(&["rev-parse", "--git-dir"]).is_ok();
    let base = if in_repo {
        match git.current_branch() {
            Ok(Some(branch)) if git.rev_parse(&branch).is_ok() => branch,
            _ => {
                return Err(
                    "no run can start yet: the repository has no checked-out branch \
                     with a commit to base the work on"
                        .to_string(),
                );
            }
        }
    } else {
        "main".to_string()
    };
    let run_id = format!("r{}", SystemClock.now_ms() / 1000);
    let integration = format!("integration/{run_id}");
    let mut made = false;
    if in_repo && !git.branch_exists(&integration).unwrap_or(false) {
        git.run(&["branch", &integration, &base]).map_err(|err| {
            format!("could not create the integration branch {integration:?} from {base:?}: {err}")
        })?;
        made = true;
    }
    let mut events = vec![EventKind::RunStarted {
        run_id,
        repo: repo.to_string_lossy().to_string(),
        base_branch: base,
        integration_branch: integration.clone(),
    }];
    if made {
        events.push(EventKind::Resource {
            action: ResourceAction::Created,
            kind: ResourceKind::Branch,
            name: integration,
            task: None,
        });
    }
    Ok(events)
}

/// Delivers a task's latest brief to its agent again and records that it went.
///
/// The record is a progress line, which is what retires a `brief not delivered`
/// card (`shprd_views::cards::card`): the card clears only once the delivery
/// succeeded, so a refusal leaves it standing with its button.
fn resend_brief(ctx: &Context<'_>, task: &str) -> Result<ActionReply, ApiReject> {
    let engine = ctx.engine.ok_or_else(|| {
        ApiReject::refused("this service was started without a host, so it cannot deliver a brief")
    })?;
    let (folded, _) = ledger::load(ctx.repo).map_err(read_error)?;
    if !folded.tasks.contains_key(task) {
        return Err(ApiReject::unknown_task(task));
    }
    engine.resend(ctx.repo, task).map_err(ApiReject::refused)?;
    let kind = EventKind::TaskStatus {
        task: task.to_string(),
        message: status_line("brief resent"),
        progress: None,
    };
    commit(ctx, kind)
}

/// Starts a task's review again: closes its reviewer and delivers the review once more.
///
/// The engine records the new review request itself, which is what retires the
/// `review kickoff not delivered` card (`shprd_views::cards::card`); a refusal
/// (the reviewer's own words) leaves the card standing, with its button.
fn review_again(ctx: &Context<'_>, task: &str) -> Result<ActionReply, ApiReject> {
    let engine = ctx.engine.ok_or_else(|| {
        ApiReject::refused("this service was started without a host, so it cannot start a review")
    })?;
    let (folded, _) = ledger::load(ctx.repo).map_err(read_error)?;
    if !folded.tasks.contains_key(task) {
        return Err(ApiReject::unknown_task(task));
    }
    engine
        .review_again(ctx.repo, task)
        .map_err(ApiReject::refused)?;
    let seq = ledger::last_seq(ctx.repo)
        .map_err(|err| ApiReject::internal(format!("could not read the run log: {err}")))?;
    ctx.hub.publish(seq);
    folded_task(ctx.repo, task, seq)
}

/// Starts an attempt at `task` through the binary's spawn path.
///
/// The transition rules are the spawn's own: they refuse a task that already
/// landed, one whose dependencies have not landed, one another task's scope
/// overlaps and a second attempt while the first is unfinished. Nothing is
/// appended here — the spawn appends its own `spawned` event — so the reply is
/// the task as the log now reads it.
fn spawn(ctx: &Context<'_>, task: &str, verb: &str) -> Result<ActionReply, ApiReject> {
    let engine = ctx.engine.ok_or_else(|| {
        ApiReject::refused(format!(
            "this service was started without a host, so it cannot {verb} a task's agent"
        ))
    })?;
    engine.start(ctx.repo, task).map_err(ApiReject::refused)?;
    let seq = ledger::last_seq(ctx.repo)
        .map_err(|err| ApiReject::internal(format!("could not read the run log: {err}")))?;
    ctx.hub.publish(seq);
    folded_task(ctx.repo, task, seq)
}

/// Stops whatever is running on `task`: closes its space on the host, then
/// records that the attempt's agent is gone.
///
/// Closing the space is only half of it. The host forgets a closed space, so a
/// stop that wrote nothing left the fold saying `working` for ever and every
/// retry refused (M10 gate bug 1). The event is what makes the task read
/// *Needs you · Agent stopped* and what makes `task.retry` allowed (Shepherdr's
/// rule, M7a §5). A task that already handed in keeps its status: the hand-in is
/// still the engine's to review and land, and closing its tab takes nothing away
/// from it.
fn stop(ctx: &Context<'_>, task: &str) -> Result<ActionReply, ApiReject> {
    let engine = ctx.engine.ok_or_else(|| {
        ApiReject::refused(
            "this service was started without a host, so it cannot stop a task's agent",
        )
    })?;
    // A stop names a task the run holds: closing the space of a task nobody
    // added would be closing whatever else happens to be labelled that way.
    let (folded, _) = ledger::load(ctx.repo).map_err(read_error)?;
    let found = folded
        .tasks
        .get(task)
        .ok_or_else(|| ApiReject::unknown_task(task))?;
    let attempt = found
        .latest_attempt()
        .map(|attempt| attempt.n)
        .ok_or_else(|| {
            ApiReject::refused(format!(
                "{task} has no agent to stop: nothing has been started on it"
            ))
        })?;
    // The rules are asked before the host is: a stop they would refuse must not
    // close a space first and then leave the log saying the agent is still
    // working.
    let kind = EventKind::TaskStopped {
        task: task.to_string(),
        attempt,
    };
    folded
        .check_as(ctx.actor, &kind, SystemClock.now_ms())
        .map_err(|err| ApiReject::refused(err.to_string()))?;
    engine.stop(ctx.repo, task).map_err(ApiReject::refused)?;
    commit(ctx, kind)
}

/// Moves a handed-in task back to Working, as `shprd task reopen` does.
///
/// The rules decide: only a human, only a Reported or Passed task, only its
/// newest attempt. Nothing outside the log is touched: the worktree and branch
/// stay, and the worker hands in again.
fn reopen(ctx: &Context<'_>, task: &str) -> Result<ActionReply, ApiReject> {
    let (folded, _) = ledger::load(ctx.repo).map_err(read_error)?;
    let found = folded
        .tasks
        .get(task)
        .ok_or_else(|| ApiReject::unknown_task(task))?;
    let attempt = found
        .latest_attempt()
        .map(|attempt| attempt.n)
        .ok_or_else(|| {
            ApiReject::refused(format!(
                "{task} has no attempt to reopen: nothing has been started on it"
            ))
        })?;
    let reply = commit(
        ctx,
        EventKind::TaskReopened {
            task: task.to_string(),
            attempt,
        },
    )?;
    start_reopened(ctx, task);
    Ok(reply)
}

/// Starts an agent on a task a person just reopened, on the worktree it has.
///
/// A reopen that left the task Working with nobody on it is the board lying:
/// the person asked for the work to go on. The start is the spawn path a retry
/// uses, so the worktree is reused and the brief says why. A start that cannot
/// be made now (the cap, a host that did not answer) is not an error of the
/// reopen, which is recorded: the service's next pass plans the same start.
fn start_reopened(ctx: &Context<'_>, task: &str) {
    if let Some(engine) = ctx.engine
        // The scheduler never starts a task that has a live worker, and neither
        // does this path: a worker still running (or a host that cannot say)
        // leaves the task Queued for the next pass.
        && engine.is_live(ctx.repo, task) == Some(false)
        && engine.start(ctx.repo, task).is_ok()
        && let Ok(seq) = ledger::last_seq(ctx.repo)
    {
        ctx.hub.publish(seq);
    }
}

/// Accepts a task's work at the head its branch is at, as `shprd approve` does.
///
/// The approval is pinned to a commit: what the person read is what they agreed
/// to, so a branch that moved after it has to be accepted again. Where the
/// land step lands the task by itself, nothing waits for an approval and
/// recording one would be a decision with no effect, so the action is refused
/// instead. Where the land step asks the person (`tasks.merge = ask`, a
/// protected branch, or a protected path), the Accept is taken.
fn accept(ctx: &Context<'_>, task: &str) -> Result<ActionReply, ApiReject> {
    let (mut folded, _) = ledger::load(ctx.repo).map_err(read_error)?;
    // A task whose review rounds are spent shows `Accept anyway` on its row: the
    // press is the person's answer `take it as it is` to the open card (the
    // override, recorded as theirs) and the Accept itself, in one step.
    let spent = folded.tasks.get(task).and_then(|found| {
        shprd_core::gate::spent_review_card(&folded, found, SystemClock.now_ms())
    });
    let overrode = spent.is_some();
    if let Some(card) = spent {
        answer_ask(ctx, task, &card, shprd_core::gate::TAKE_IT_CHOICE)?;
        folded = ledger::load(ctx.repo).map_err(read_error)?.0;
    }
    if !folded.tasks.contains_key(task) {
        return Err(ApiReject::unknown_task(task));
    }
    // Whose turn it is is the land step's own reading (the settings, the branch
    // the landing writes, the protected list and the protected paths), the same
    // one the board's For-you list uses: an Accept is refused only where the
    // engine lands the task by itself, never where the board offers it.
    if let Some(policy) = ctx.merge {
        let waits = crate::snapshot::land_waits(ctx.repo, ctx.home, &folded);
        // Already accepted and waiting its turn in the landing queue: pressing
        // Accept again changes nothing, and is no mistake to refuse.
        if waits.queue.iter().any(|queued| queued == task) {
            return folded_task(ctx.repo, task, folded.last_seq);
        }
        if waits.engine.contains(task) {
            return refuse_engine_lands(ctx, &folded, task, policy, overrode);
        }
    }
    accept_head(ctx, task)
}

/// The Accept of a task the engine lands by itself: refused, unless the press
/// was the override of a spent review (recorded already).
fn refuse_engine_lands(
    ctx: &Context<'_>,
    folded: &shprd_core::state::RunState,
    task: &str,
    policy: shprd_core::config::MergePolicy,
    overrode: bool,
) -> Result<ActionReply, ApiReject> {
    let _ = policy;
    if overrode {
        // The override is recorded; the engine lands the task itself.
        return folded_task(ctx.repo, task, folded.last_seq);
    }
    Err(ApiReject::refused(format!(
        "nothing waits for an acceptance: {task} lands on its own once its checks pass; the run's pull request is the one thing you approve"
    )))
}

/// Records the person's Accept of the task's branch tip, joining the landing
/// queue behind the tasks accepted before it.
fn accept_head(ctx: &Context<'_>, task: &str) -> Result<ActionReply, ApiReject> {
    let (mut folded, _) = ledger::load(ctx.repo).map_err(read_error)?;
    let mut found = folded
        .tasks
        .get(task)
        .ok_or_else(|| ApiReject::unknown_task(task))?
        .clone();
    let mut head = head_of(ctx.repo, &found)?;
    // The engine brings the base into a branch that waited behind other tasks:
    // a merge that only brought the base in leaves the review standing, so the
    // Accept is never refused because main moved. The re-pin is the one the
    // engine's own pass would record.
    if shprd_core::rules::moved_after_review(&found, &head) {
        let local = shprd_git::land::lands_locally(&shprd_git::git::Git::new(ctx.repo));
        if let Some(kind) = crate::tick::repin_event(ctx.repo, local, &folded, &found) {
            commit(ctx, kind)?;
            folded = ledger::load(ctx.repo).map_err(read_error)?.0;
            found = folded
                .tasks
                .get(task)
                .ok_or_else(|| ApiReject::unknown_task(task))?
                .clone();
            head = head_of(ctx.repo, &found)?;
        }
    }
    let found = &*found;
    let number = found.pr.as_ref().map(|pr| pr.number).unwrap_or(0);
    // A branch whose only commits after its review are shprd's own clean merges
    // of the base says what the reviewed one said: its reviewed commit moves to
    // the tip first, so bringing a task up to date never blocks an Accept.
    let repinned;
    let found = if shprd_core::rules::moved_after_review(found, &head)
        && repin_clean_merges(ctx, found, &head)?
    {
        repinned = ledger::load(ctx.repo).map_err(read_error)?.0;
        repinned
            .tasks
            .get(task)
            .ok_or_else(|| ApiReject::unknown_task(task))?
    } else {
        found
    };
    // What a person approves is what a reviewer saw, at the commit a landing
    // pushes: the branch tip read just now, never a forge head remembered from
    // an earlier pass, so a restart leaves nothing to fall back on. The one rule
    // the planner, the land step and the CLI verbs ask.
    if let Err(refusal) = shprd_core::rules::may_land(found, &head) {
        return Err(ApiReject::refused(format!(
            "{task} cannot be accepted: {refusal}"
        )));
    }
    let kind = EventKind::TaskApproved {
        task: task.to_string(),
        number,
        head_sha: head,
    };
    commit(ctx, kind)
}

/// Moves `task`'s reviewed commit to `head` when the commits after the review
/// are only merges that brought in nothing of the task's own, and records it.
/// Returns whether it did; a failed ledger write is refused with its own reason.
fn repin_clean_merges(ctx: &Context<'_>, task: &Task, head: &str) -> Result<bool, ApiReject> {
    let (Some(attempt), Some(reviewed)) = (
        task.latest_attempt(),
        shprd_core::rules::reviewed_head(task),
    ) else {
        return Ok(false);
    };
    if !matches!(
        shprd_git::changed::only_merges_since(ctx.repo, reviewed, head),
        Ok(true)
    ) {
        return Ok(false);
    }
    match ledger::commit(
        ctx.repo,
        ctx.actor,
        EventKind::ReviewRepinned {
            task: task.id.clone(),
            attempt: attempt.n,
            from: reviewed.to_string(),
            head: head.to_string(),
        },
    ) {
        Ok(_) => Ok(true),
        Err(e) => Err(commit_error(e)),
    }
}

/// The commit a task's branch is at, which is what an acceptance names.
///
/// The attempt's worktree is asked first, exactly as `shprd approve` asks it, so
/// the approval names the commit landing reads; a worktree the janitor already
/// removed falls back to the branch in the repository. A branch nobody can read
/// is refused with the path that was tried, because that is the thing to look
/// at.
fn head_of(repo: &Path, task: &Task) -> Result<String, ApiReject> {
    let attempt = task.latest_attempt().ok_or_else(|| {
        ApiReject::refused(format!(
            "{} has no attempt to accept: nothing has been written on its branch",
            task.id
        ))
    })?;
    // The branch's tip, as the planner, the board and the land step read it
    // (`shprd_git::land::task_tip`): never the worktree's `HEAD`.
    let mut tried = Vec::new();
    let worktree = Path::new(&attempt.worktree);
    for dir in [worktree, repo] {
        if !dir.is_dir() {
            tried.push(format!("{} (missing)", dir.display()));
            continue;
        }
        match shprd_git::land::tip_of_branch(dir, &attempt.branch) {
            Ok(head) if !head.trim().is_empty() => return Ok(head.trim().to_string()),
            Ok(_) => tried.push(format!("{} (no commit)", dir.display())),
            Err(err) => tried.push(format!("{} ({err})", dir.display())),
        }
    }
    Err(ApiReject::refused(format!(
        "could not read the head of {}'s branch {}: {}",
        task.id,
        attempt.branch,
        tried.join(", ")
    )))
}

/// Every ask still open for the run's tasks at `now_ms`, oldest first.
pub(crate) fn list_asks(repo: &Path, now_ms: u64) -> Result<AskListDto, ApiReject> {
    let (state, _) = ledger::load(repo).map_err(read_error)?;
    Ok(AskListDto {
        asks: snapshot::open_asks(&state, now_ms),
    })
}

/// Whether answering `ask` with `answer` also records something only a person
/// may decide: an override, a drop, a reopen, a readmit, a sync or a run close.
///
/// The answer route asks this before it accepts a bare token (NS1).
pub(crate) fn answer_confirms(repo: &Path, task: &str, ask: &str, answer: &str) -> bool {
    let Ok((state, _)) = ledger::load(repo) else {
        // Unreadable: treat it as the stricter case.
        return true;
    };
    let followup = state
        .tasks
        .get(task)
        .and_then(|found| shprd_core::gate::rounds_spent_followup(found, ask, answer));
    followup.is_some()
        || shprd_core::gate::answer_releases_gate(ask, answer)
        || !matches!(proposal_of(&state, task, ask, answer), Ok(None))
}

/// What a failed commit of a claimed answer leaves, and what the caller is told.
///
/// The log could not be read or written (a lock timeout, say): the claimed file
/// may already have been read by a waiting hook, so it is kept and the service's
/// reconcile records it (NS25). Deleting it would leave a hook acting on an
/// answer the log never holds. A rule's refusal wrote nothing, so the file is
/// removed and the card can be tried again.
fn commit_failed(
    queue: &shprd_core::ask::AskQueue,
    task: &str,
    ask: &str,
    err: CommitError,
) -> ApiReject {
    if matches!(err, CommitError::Read(_) | CommitError::Log(_)) {
        return with_prefix(
            commit_error(err),
            "your answer was saved but not yet recorded; if the card is still open after a moment, press your answer again: ",
        );
    }
    if let Ok(path) = queue.answer_path(task, ask) {
        let _ = std::fs::remove_file(path);
    }
    with_prefix(
        commit_error(err),
        "your answer was not recorded and the card is still open: ",
    )
}

/// Serializes the claim-and-commit of every answer this service takes.
static ANSWER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Answers one ask, exactly once, and records it in the log.
///
/// The queue file is claimed first: its atomic create-new answer is what makes
/// two cards racing for the same ask leave one winner. The event is appended
/// second, under the log's own lock, and if a rule refuses it the claimed
/// answer is put back so the card can be tried again.
pub(crate) fn answer_ask(
    ctx: &Context<'_>,
    task: &str,
    ask: &str,
    answer: &str,
) -> Result<AskReply, ApiReject> {
    if answer.trim().is_empty() {
        return Err(ApiReject::bad_request(
            "an answer needs at least one character",
        ));
    }
    // A spent review's card acts on its answer, and the rules are asked before
    // anything is written: an answer whose consequence they would refuse (a
    // task already dropped, say) must not be consumed and then do nothing.
    let (before, _) = ledger::load(ctx.repo).map_err(read_error)?;
    let followup = before
        .tasks
        .get(task)
        .and_then(|found| shprd_core::gate::rounds_spent_followup(found, ask, answer));
    if let Some(kind) = &followup {
        before
            .check_as(ctx.actor, kind, SystemClock.now_ms())
            .map_err(|err| ApiReject::refused(err.to_string()))?;
    }
    // A stuck review's `review again` needs a host to start the reviewer on.
    let review_again = ask.starts_with(shprd_core::review::STUCK_ASK_PREFIX)
        && answer
            .trim()
            .eq_ignore_ascii_case(shprd_core::review::REVIEW_AGAIN_CHOICE);
    if review_again && !ctx.engine.is_some_and(Engine::can_review_again) {
        return Err(ApiReject::refused(
            "this service was started without a host, so it cannot start a review",
        ));
    }
    // A proposal card's `confirm` is the person running the verb the card
    // names. The rules are asked first, so an answer the rules would refuse is
    // not consumed; a sync is no event alone, so it is run after the answer.
    let proposal = match proposal_of(&before, task, ask, answer)? {
        Some(Proposal::Event(kind)) => {
            before
                .check_as(ctx.actor, &kind, SystemClock.now_ms())
                .map_err(|err| ApiReject::refused(err.to_string()))?;
            Some(Proposal::Event(kind))
        }
        other => other,
    };
    let queue = shprd_core::ask::AskQueue::for_repo(ctx.repo);
    let now_ms = SystemClock.now_ms();
    // Claim and commit are one step per service: without the lock a second
    // answer in other words could replace the claimed file between the first
    // answer's claim and its commit, leaving the log with one answer and the
    // hook with the other. The first answer wins in both.
    let answer_guard = ANSWER_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let answered = claim_answer(ctx.repo, &queue, task, ask, answer, now_ms)?;
    // The answer and what it confirms are one decision: the card's answer is
    // the person's confirmation, so what it chose (the override `take it as it
    // is` means, a drop, the verb a proposal names) is recorded as theirs in
    // the same write, all or none. A card is never left answered with its
    // consequence missing.
    let mut kinds = vec![EventKind::AskAnswered {
        task: task.to_string(),
        ask: ask.to_string(),
        answer: answer.to_string(),
    }];
    kinds.extend(followup);
    // A confirmed reopen is acted on once it is recorded: an agent is started.
    let reopened = match &proposal {
        Some(Proposal::Event(EventKind::TaskReopened { task, .. })) => Some(task.clone()),
        _ => None,
    };
    let proposal = match proposal {
        Some(Proposal::Event(kind)) => {
            kinds.push(kind);
            None
        }
        other => other,
    };
    let rest: Vec<EventKind> = kinds.iter().skip(1).cloned().collect();
    let events = match ledger::commit_batch(ctx.repo, ctx.actor, kinds) {
        Ok(events) if !events.is_empty() => events,
        Ok(_) => return Err(ApiReject::internal("an answer wrote no event")),
        // The service's own reconcile pass can log a claimed answer file in the
        // gap between the claim and this commit. The answer is then recorded
        // exactly as given, so it is not undone (that would delete a file a
        // waiting caller reads) and not refused: only what it confirms, if
        // anything, is still to write. Only that refusal is taken this way: any
        // other failure, or a logged answer in other words, is still refused.
        Err(CommitError::Refused(shprd_core::rules::RuleError::AskAlreadyAnswered { .. }))
            if answer_is_logged(ctx.repo, task, ask, answer) =>
        {
            if rest.is_empty() {
                Vec::new()
            } else {
                ledger::commit_batch(ctx.repo, ctx.actor, rest).map_err(|err| {
                    with_prefix(
                        commit_error(err),
                        "your answer was recorded but what it confirms was not: ",
                    )
                })?
            }
        }
        Err(err) => return Err(commit_failed(&queue, task, ask, err)),
    };
    drop(answer_guard);
    for written in &events {
        ctx.hub.publish(written.seq);
    }
    if let Some(reopened) = reopened {
        start_reopened(ctx, &reopened);
    }
    match proposal {
        // Written with the answer above.
        Some(Proposal::Event(_)) | None => {}
        Some(Proposal::Sync) => {
            run_a_verb(ctx, "sync")?;
            // The verb wrote its own event from its own process.
            if let Ok((state, _)) = ledger::load(ctx.repo) {
                ctx.hub.publish(state.last_seq);
            }
        }
        Some(Proposal::RunClose) => {
            // `shprd run close` also moves the finished log to
            // `.shprd/runs/<run-id>.jsonl`, so the next run starts clean.
            run_a_verb(ctx, "run close")?;
            if let Ok((state, _)) = ledger::load(ctx.repo) {
                ctx.hub.publish(state.last_seq);
            }
        }
    }
    if review_again && let Some(engine) = ctx.engine {
        // The answer is the person's word that the old reviewer is gone, so
        // the new one replaces it; a refusal is the review's own words.
        engine
            .review_again(ctx.repo, task)
            .map_err(ApiReject::refused)?;
    }
    if let Some(step) = ctx.after_write {
        step.call(ctx.repo);
    }
    let (state, _) = ledger::load(ctx.repo).map_err(read_error)?;
    let asked: AskDto = state
        .asks
        .get(&(task.to_string(), ask.to_string()))
        .map(snapshot::ask)
        .unwrap_or_else(|| AskDto {
            id: answered.id,
            task: answered.task,
            kind: answered.kind.into(),
            text: answered.text,
            options: answered.options,
            created_at_ms: answered.created_at_ms,
            expires_at_ms: answered.expires_at_ms,
        });
    Ok(AskReply {
        ok: true,
        ask: asked,
    })
}

/// Claims the ask's answer file for `answer`.
///
/// An answer file the log never recorded is what a reconcile left open for the
/// person (NS12), or one a hook was handed by hand: it is no decision of the
/// person's. Their own answer takes it over: the very same words reuse it, and
/// different words replace it, so a leftover never pins a card to one answer
/// (MS11). A file for an ask the log shows answered is never touched.
fn claim_answer(
    repo: &Path,
    queue: &shprd_core::ask::AskQueue,
    task: &str,
    ask: &str,
    answer: &str,
    now_ms: u64,
) -> Result<shprd_core::ask::Ask, ApiReject> {
    let leftover = queue.answer_of(task, ask).ok().flatten();
    if let Some(file) = leftover
        && ask_open_in_log(repo, task, ask)
    {
        if file.text == answer {
            return queue.read(task, ask).map_err(ask_error);
        }
        if let Ok(path) = queue.answer_path(task, ask) {
            let _ = std::fs::remove_file(path);
        }
    }
    queue.answer(task, ask, answer, now_ms).map_err(ask_error)
}

/// Whether the log shows the ask raised and still unanswered.
fn ask_open_in_log(repo: &Path, task: &str, ask: &str) -> bool {
    ledger::load(repo).is_ok_and(|(state, _)| {
        state
            .asks
            .get(&(task.to_string(), ask.to_string()))
            .is_some_and(|record| record.answer.is_none())
    })
}

/// Whether the log already holds exactly `answer` for the ask.
fn answer_is_logged(repo: &std::path::Path, task: &str, ask: &str, answer: &str) -> bool {
    ledger::load(repo).is_ok_and(|(state, _)| {
        state
            .asks
            .get(&(task.to_string(), ask.to_string()))
            .and_then(|record| record.answer.as_ref())
            .is_some_and(|logged| logged.text == answer)
    })
}

/// What a confirmed proposal card runs.
///
/// One is built per confirmed card and consumed at once, so the event is kept
/// inline rather than boxed for the size of its largest kind.
#[allow(clippy::large_enum_variant)]
enum Proposal {
    /// A verb that is one event, checked by the rules before the answer.
    Event(EventKind),
    /// `shprd sync`, which merges in the integration worktree.
    Sync,
    /// `shprd run close`, which ends the run once its work is done.
    ///
    /// It is the run's verb, not a task's, so it is not an event this service
    /// can append: the verb itself asks the rules, closes the tabs the run left
    /// open and records the refusal or the end. Running the binary's own verb is
    /// what keeps the button and `shprd run close` one implementation.
    RunClose,
}

/// The id every `shprd agent propose` card begins with.
const PROPOSE_ASK_PREFIX: &str = "propose-";

/// What a proposal card's confirming choice begins with.
const PROPOSE_CONFIRM: &str = "confirm ";

/// The first word of the run's close command, as its card's confirmation spells
/// it: `confirm run close`.
const CLOSE_WORD: &str = "run";

/// The verb a confirmed proposal card stands for, or `None` when `ask` is not
/// a proposal or `answer` is not its confirmation (`leave it`, anything else).
///
/// The card's shape is `shprd agent propose`'s: id `propose-<verb>-<n>`, a
/// `confirm <verb> [<subject>]` choice and a `reason: ` line in the text. The
/// answer must be the confirmation for the verb in the id, so a free-typed
/// answer cannot run another verb.
fn proposal_of(
    state: &shprd_core::state::RunState,
    task: &str,
    ask: &str,
    answer: &str,
) -> Result<Option<Proposal>, ApiReject> {
    let Some(rest) = ask.strip_prefix(PROPOSE_ASK_PREFIX) else {
        return Ok(None);
    };
    let verb = rest.split('-').next().unwrap_or_default();
    let Some(chosen) = answer.trim().strip_prefix(PROPOSE_CONFIRM) else {
        return Ok(None);
    };
    let (word, subject) = match chosen.trim().split_once(' ') {
        Some((word, subject)) => (word, subject.trim()),
        None => (chosen.trim(), ""),
    };
    // `run close` is two words in the command the card prints, and its id is
    // still `propose-close-<n>`: the id spells the verb's own word, and the
    // choice spells the command a person would type. So a close card matches on
    // either the two words or the one, and no other card's confirmation does.
    let matches_verb = word == verb || (word == CLOSE_WORD && subject == verb);
    if !matches_verb {
        return Ok(None);
    }
    let record = state
        .asks
        .get(&(task.to_string(), ask.to_string()))
        .ok_or_else(|| ApiReject::refused(format!("{ask} is not an ask of {task}")))?;
    // Only the choices the card offered count: the subject is the card's, not
    // free text.
    if !record.options.iter().any(|option| option == answer.trim()) {
        return Ok(None);
    }
    let reason = record
        .text
        .split_once("\nreason: ")
        .map(|(_, reason)| reason.trim().to_string())
        .unwrap_or_default();
    let found = state
        .tasks
        .get(task)
        .ok_or_else(|| ApiReject::unknown_task(task))?;
    let kind = match verb {
        "drop" => EventKind::TaskDropped {
            task: task.to_string(),
            reason,
        },
        "reopen" => EventKind::TaskReopened {
            task: task.to_string(),
            attempt: found
                .latest_attempt()
                .map(|attempt| attempt.n)
                .ok_or_else(|| ApiReject::refused(format!("{task} has no attempt to reopen")))?,
        },
        "override" => EventKind::Override {
            task: task.to_string(),
            rule: subject.to_string(),
            reason,
            attempt: None,
            gate: None,
        },
        "readmit" => EventKind::Available {
            agent: subject.to_string(),
            reason,
        },
        "sync" => return Ok(Some(Proposal::Sync)),
        "close" => return Ok(Some(Proposal::RunClose)),
        other => {
            return Err(ApiReject::refused(format!(
                "{other:?} is not a verb a proposal can name"
            )));
        }
    };
    Ok(Some(Proposal::Event(kind)))
}

/// Runs one of the run's verbs as the person, through the engine the binary
/// wired.
///
/// A proposal card is the person's own confirmation, so what it runs is the
/// person's verb, by the binary the service was started from: the merge, the
/// close, the lock and the event are one implementation.
///
/// The service's binary is what runs it, not a copy of the verb here: a service
/// without one refuses rather than pretending, the same way it refuses a stop
/// with no host.
fn run_a_verb(ctx: &Context<'_>, verb: &str) -> Result<(), ApiReject> {
    let engine = ctx.engine.ok_or_else(|| {
        ApiReject::refused(format!(
            "this service was started without a host, so it cannot run `shprd {verb}`"
        ))
    })?;
    engine.run_verb(ctx.repo, verb).map_err(ApiReject::refused)
}

/// Answers one finding or decision of a task's review, and records it.
///
/// The answer is an event: the remark's own ask is raised in the log, then
/// answered through [`answer_ask`], so the first answer stands and the log is
/// the only copy. A finding or decision the review never listed is refused
/// before anything is written.
pub(crate) fn answer_remark(
    ctx: &Context<'_>,
    task: &str,
    request: &crate::dto::AnswerRemarkRequest,
) -> Result<AskReply, ApiReject> {
    use shprd_core::review::{self, RemarkAnswer};
    let remark = request.remark();
    let answer: RemarkAnswer =
        RemarkAnswer::try_from(request.answer).map_err(ApiReject::refused)?;
    let (state, _) = ledger::load(ctx.repo).map_err(read_error)?;
    if !state.tasks.contains_key(task) {
        return Err(ApiReject::unknown_task(task));
    }
    let report = ctx
        .engine
        .and_then(|engine| engine.report(ctx.repo, task, request.attempt))
        .ok_or_else(|| {
            ApiReject::refused(format!(
                "the review of {task} attempt {} has no report to answer",
                request.attempt
            ))
        })?;
    let title = review::remark_title(&report, request.attempt, remark)
        .map_err(|err| ApiReject::refused(err.to_string()))?;
    let id = review::remark_ask(request.attempt, remark);
    let already = state
        .asks
        .values()
        .find(|ask| ask.task == task && ask.id == id);
    if already.is_some_and(|ask| ask.answer.is_some()) {
        return Err(ApiReject::refused(format!(
            "{task}: that remark was already answered"
        )));
    }
    if already.is_none() {
        let now_ms = SystemClock.now_ms();
        let text = review::remark_text(task, remark, &title);
        let options = review::remark_options();
        let raised = EventKind::AskRaised {
            task: task.to_string(),
            ask: id.clone(),
            ask_kind: shprd_core::ask::AskKind::Question,
            text: text.clone(),
            options: options.clone(),
            created_at_ms: now_ms,
            expires_at_ms: None,
        };
        state
            .check_as(ctx.actor, &raised, now_ms)
            .map_err(|err| ApiReject::refused(err.to_string()))?;
        let queue = shprd_core::ask::AskQueue::for_repo(ctx.repo);
        let ask = shprd_core::ask::Ask::new(
            id.clone(),
            task.to_string(),
            shprd_core::ask::AskKind::Question,
            text,
            now_ms,
        )
        .with_options(options);
        match queue.raise(&ask) {
            Ok(()) | Err(shprd_core::ask::AskError::AlreadyRaised { .. }) => {}
            Err(err) => return Err(ask_error(err)),
        }
        let event = ledger::commit(ctx.repo, ctx.actor, raised).map_err(commit_error)?;
        ctx.hub.publish(event.seq);
    }
    answer_ask(ctx, task, &id, answer.text())
}

/// The decisions the review of `task`'s `attempt` listed, with the answers the
/// log holds: the data the "ready to land" card shows.
///
/// `attempt` defaults to the task's latest. A review with no readable report
/// lists none.
pub(crate) fn decisions_of(
    repo: &Path,
    engine: Option<&Engine>,
    task: &str,
    attempt: Option<u32>,
) -> Result<crate::dto::DecisionsDto, ApiReject> {
    let (state, _) = ledger::load(repo).map_err(read_error)?;
    let found = state
        .tasks
        .get(task)
        .ok_or_else(|| ApiReject::unknown_task(task))?;
    let attempt = attempt
        .or_else(|| found.attempts.last().map(|latest| latest.n))
        .unwrap_or(0);
    let decisions = engine
        .and_then(|engine| engine.report(repo, task, attempt))
        .map(|report| {
            shprd_core::review::decisions_to_confirm(&state, task, attempt, &report)
                .into_iter()
                .map(crate::dto::DecisionDto::from)
                .collect()
        })
        .unwrap_or_default();
    Ok(crate::dto::DecisionsDto { attempt, decisions })
}

/// Maps an ask-queue failure to the status a client sees.
fn ask_error(err: shprd_core::ask::AskError) -> ApiReject {
    use shprd_core::ask::AskError;
    match &err {
        AskError::UnknownAsk { .. } => ApiReject::new(
            axum::http::StatusCode::NOT_FOUND,
            crate::dto::ErrorCode::NotFound,
            err.to_string(),
        ),
        AskError::AlreadyAnswered { .. } | AskError::Expired { .. } => {
            ApiReject::refused(err.to_string())
        }
        AskError::InvalidName { .. } | AskError::NotAChoice { .. } => {
            ApiReject::bad_request(err.to_string())
        }
        AskError::Io { .. } | AskError::Parse { .. } | AskError::AlreadyRaised { .. } => {
            ApiReject::internal(err.to_string())
        }
    }
}

/// Appends one event and answers with the task it was about, folded again.
///
/// Every arm above ends here, so a new action cannot forget the rule check, the
/// wake-up, the binary's after-write step, or the fold the reply carries.
pub(crate) fn commit(ctx: &Context<'_>, kind: EventKind) -> Result<ActionReply, ApiReject> {
    let event = ledger::commit(ctx.repo, ctx.actor, kind).map_err(commit_error)?;
    published(ctx, &event)
}

/// Appends a `TaskAdded`, naming it the next free `<PREFIX>-<n>` when `task` is
/// `None`, then wakes the waiters like every other write.
pub(crate) fn commit_new_task(
    ctx: &Context<'_>,
    task: Option<String>,
    kind: EventKind,
    hold: bool,
    mode: shprd_core::event::TaskMode,
) -> Result<ActionReply, ApiReject> {
    let event =
        ledger::commit_task_added(ctx.repo, ctx.actor, task, &ctx.id_prefix, kind, hold, mode)
            .map_err(commit_error)?;
    // A task that is not held starts on the next pass: ask for it now, the way
    // the coordinator's own `task add` does, so the board's dialog and the
    // coordinator start a task the same way.
    if !hold {
        crate::tick::request_tick(ctx.repo);
    }
    published(ctx, &event)
}

/// The steps after an event is written: the wake-up, the binary's after-write
/// step and the reply carrying the task folded again.
fn published(ctx: &Context<'_>, event: &Event) -> Result<ActionReply, ApiReject> {
    let task = event_task(&event.kind);
    ctx.hub.publish(event.seq);
    if let Some(step) = ctx.after_write {
        step.call(ctx.repo);
    }
    match task {
        Some(task) => folded_task(ctx.repo, &task, event.seq),
        None => Ok(ActionReply {
            ok: true,
            seq: event.seq,
            task: None,
            dropped: Vec::new(),
            skipped: Vec::new(),
        }),
    }
}

/// The task an event is about, when it names one.
fn event_task(kind: &EventKind) -> Option<String> {
    match kind {
        EventKind::TaskAdded { task, .. }
        | EventKind::TaskStatus { task, .. }
        | EventKind::TaskDropped { task, .. }
        | EventKind::TaskStopped { task, .. }
        | EventKind::TaskReopened { task, .. }
        | EventKind::TaskApproved { task, .. } => Some(task.clone()),
        _ => None,
    }
}

/// One reply: the log's sequence, and the task it names as the log now reads it.
fn folded_task(repo: &Path, task: &str, seq: u64) -> Result<ActionReply, ApiReject> {
    let (folded, _) = ledger::load(repo).map_err(read_error)?;
    let now_ms = SystemClock.now_ms();
    let folded: Option<TaskDto> = folded
        .tasks
        .get(task)
        .map(|found| snapshot::task_of(&folded, found, now_ms));
    Ok(ActionReply {
        ok: true,
        seq,
        task: folded,
        dropped: Vec::new(),
        skipped: Vec::new(),
    })
}

/// Maps an append failure to the status a client sees.
fn commit_error(err: CommitError) -> ApiReject {
    match err {
        // A rule refused it, so nothing was written: the client may fix the
        // request, and a retry of the same one will fail the same way.
        CommitError::Refused(rule) => ApiReject::refused(rule.to_string()),
        CommitError::Read(read) => read_error(read),
        CommitError::Log(log) => ApiReject::from(log),
    }
}

/// The same refusal with `prefix` before its words.
fn with_prefix(mut reject: ApiReject, prefix: &str) -> ApiReject {
    reject.body.message = format!("{prefix}{}", reject.body.message);
    reject
}

/// Maps a read or fold failure. A log that does not fold is the service's
/// problem, not the client's.
fn read_error(err: ReadError) -> ApiReject {
    ApiReject::internal(err.to_string())
}

/// Records answers that were written to the queue but never logged.
///
/// Answering writes the answer file and then appends `AskAnswered`; a service
/// killed between the two leaves a hook that got its answer and a card that stays
/// open. Run when a repository's service starts and on every tick pass: each answer file whose ask the
/// log still shows open gets its event. Returns how many were recorded.
pub(crate) fn reconcile_answers(repo: &std::path::Path) -> usize {
    let queue = shprd_core::ask::AskQueue::for_repo(repo);
    // One fold, and only the asks it shows open are looked at: an answered ask
    // costs no file read (NS29).
    let Ok((state, _)) = ledger::load(repo) else {
        return 0;
    };
    let open: Vec<(String, String, u64)> = state
        .asks
        .values()
        .filter(|record| record.answer.is_none())
        .map(|record| (record.task.clone(), record.id.clone(), record.created_at_ms))
        .collect();
    let mut recorded = 0;
    for (task, id, created_at_ms) in open {
        let Ok(Some(answer)) = queue.answer_of(&task, &id) else {
            continue;
        };
        // An answer older than its ask is a file of an earlier run that reused
        // the id, not the person's answer to this card (NS11).
        if answer.at_ms < created_at_ms {
            tracing::debug!(%task, ask = %id, "ignoring an answer file older than its ask");
            continue;
        }
        // An answer that also records what only a person may decide (an
        // override, a drop, a proposal's verb) is left open: the file may be
        // one an agent wrote by hand, and logging it as the person's would
        // forge their decision. The card's own route takes the same answer
        // again, behind the person check, and records it with what it confirms
        // (NS12).
        if answer_confirms(repo, &task, &id, &answer.text) {
            tracing::warn!(task = %task, ask = %id, "an answer file whose card confirms a decision is left open until the person answers it");
            continue;
        }
        let kind = EventKind::AskAnswered {
            task: task.clone(),
            ask: id.clone(),
            answer: answer.text,
        };
        // Recorded by the engine, never as the person: the file's writer is
        // not known.
        if let Ok(event) = ledger::commit(repo, &shprd_core::event::Actor::Engine, kind) {
            tracing::info!(task = %task, ask = %id, seq = event.seq, "recorded an answer the log was missing");
            recorded += 1;
        }
    }
    recorded
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use shprd_core::ask::AskKind;
    use shprd_core::event::Event;
    use shprd_core::state::RunState;

    use super::*;

    /// NS25: a commit that fails on the log keeps the claimed answer file; a rule's
    /// refusal removes it.
    #[test]
    fn a_log_failure_keeps_the_claimed_answer_file_and_a_refusal_removes_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let queue = shprd_core::ask::AskQueue::for_repo(tmp.path());
        queue
            .raise(&shprd_core::ask::Ask::new(
                "A1",
                "T1",
                AskKind::Question,
                "which",
                1,
            ))
            .unwrap();
        queue.answer("T1", "A1", "yes", 2).unwrap();
        let path = queue.answer_path("T1", "A1").unwrap();
        let down = CommitError::Log(shprd_core::log::LogError::Io {
            path: tmp.path().to_path_buf(),
            source: std::io::Error::other("lock timeout"),
        });
        let told = commit_failed(&queue, "T1", "A1", down);
        assert!(path.is_file(), "the file a hook may have read stays");
        assert!(
            told.body.message.contains("saved but not yet recorded"),
            "{}",
            told.body.message
        );
        let refused = CommitError::Refused(shprd_core::rules::RuleError::AskAlreadyAnswered {
            task: "T1".to_string(),
            ask: "A1".to_string(),
        });
        let told = commit_failed(&queue, "T1", "A1", refused);
        assert!(!path.exists(), "nothing was written, so the ask is freed");
        assert!(
            told.body.message.contains("card is still open"),
            "{}",
            told.body.message
        );
    }

    #[test]
    fn an_answer_file_with_no_event_is_recorded_once() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path();
        let start = [
            EventKind::RunStarted {
                run_id: "r".to_string(),
                repo: repo.to_string_lossy().into_owned(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m1".to_string(),
            },
            EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "a task".to_string(),
                scope: vec![],
                acceptance: vec!["it works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
            EventKind::AskRaised {
                task: "T1".to_string(),
                ask: "A1".to_string(),
                ask_kind: AskKind::Question,
                text: "which".to_string(),
                options: Vec::new(),
                created_at_ms: shprd_core::log::Clock::now_ms(&SystemClock),
                expires_at_ms: None,
            },
        ];
        for kind in start {
            ledger::commit(repo, &Actor::Engine, kind).unwrap();
        }
        let queue = shprd_core::ask::AskQueue::for_repo(repo);
        queue
            .raise(&shprd_core::ask::Ask::new(
                "A1",
                "T1",
                AskKind::Question,
                "which",
                1,
            ))
            .unwrap();
        // The answer file is there; the event is not (a kill between the two).
        // NS11: a file from an earlier run that reused the id is not the answer.
        queue.answer("T1", "A1", "old", 2).unwrap();
        assert_eq!(reconcile_answers(repo), 0);
        std::fs::remove_file(queue.answer_path("T1", "A1").unwrap()).unwrap();
        queue
            .answer("T1", "A1", "yes", SystemClock.now_ms() + 1)
            .unwrap();
        assert_eq!(reconcile_answers(repo), 1);
        let (state, _) = ledger::load(repo).unwrap();
        let record = &state.asks[&("T1".to_string(), "A1".to_string())];
        assert_eq!(record.answer.as_ref().map(|a| a.text.as_str()), Some("yes"));
        // NS12: a file of unknown origin is never logged as the person.
        let log = shprd_core::log::EventLog::read_all(&repo.join(".shprd").join("events.jsonl"))
            .unwrap()
            .events;
        let logged = log
            .iter()
            .find(|event| matches!(event.kind, EventKind::AskAnswered { .. }))
            .unwrap();
        assert_eq!(logged.actor, Actor::Engine);
        assert_eq!(reconcile_answers(repo), 0);
        // What `answer_ask` asks when reconcile logged its claimed answer first.
        assert!(answer_is_logged(repo, "T1", "A1", "yes"));
        assert!(!answer_is_logged(repo, "T1", "A1", "no"));
    }

    /// NS12: an answer file whose card confirms a person-only decision is never
    /// logged by reconcile; the card stays open for the person.
    #[test]
    fn reconcile_leaves_a_confirming_answer_file_open() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path();
        let text = "T1: run `drop`?\nreason: stuck";
        let options = vec!["confirm drop".to_string(), "leave it".to_string()];
        let start = [
            EventKind::RunStarted {
                run_id: "r".to_string(),
                repo: repo.to_string_lossy().into_owned(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m1".to_string(),
            },
            EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "a task".to_string(),
                scope: vec![],
                acceptance: vec!["it works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
            EventKind::AskRaised {
                task: "T1".to_string(),
                ask: "propose-drop-1".to_string(),
                ask_kind: AskKind::Question,
                text: text.to_string(),
                options: options.clone(),
                created_at_ms: shprd_core::log::Clock::now_ms(&SystemClock),
                expires_at_ms: None,
            },
        ];
        for kind in start {
            ledger::commit(repo, &Actor::Engine, kind).unwrap();
        }
        let queue = shprd_core::ask::AskQueue::for_repo(repo);
        queue
            .raise(
                &shprd_core::ask::Ask::new("propose-drop-1", "T1", AskKind::Question, text, 1)
                    .with_options(options),
            )
            .unwrap();
        // A hand-written answer that confirms the drop.
        queue
            .answer(
                "T1",
                "propose-drop-1",
                "confirm drop",
                SystemClock.now_ms() + 1,
            )
            .unwrap();
        assert_eq!(reconcile_answers(repo), 0);
        let (state, _) = ledger::load(repo).unwrap();
        let record = &state.asks[&("T1".to_string(), "propose-drop-1".to_string())];
        assert!(record.answer.is_none(), "the card stays open");
    }

    /// MS11: an answer file the log never recorded does not pin the card: the
    /// person's different answer replaces it, and an answered ask is untouched.
    #[test]
    fn a_different_answer_replaces_an_unlogged_answer_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path();
        let options = vec!["confirm drop".to_string(), "leave it".to_string()];
        for kind in [
            EventKind::RunStarted {
                run_id: "r".to_string(),
                repo: repo.to_string_lossy().into_owned(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m1".to_string(),
            },
            EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "a task".to_string(),
                scope: vec![],
                acceptance: vec!["it works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
            EventKind::AskRaised {
                task: "T1".to_string(),
                ask: "A1".to_string(),
                ask_kind: AskKind::Question,
                text: "drop?".to_string(),
                options: options.clone(),
                created_at_ms: 1,
                expires_at_ms: None,
            },
        ] {
            ledger::commit(repo, &Actor::Engine, kind).unwrap();
        }
        let queue = shprd_core::ask::AskQueue::for_repo(repo);
        queue
            .raise(
                &shprd_core::ask::Ask::new("A1", "T1", AskKind::Question, "drop?", 1)
                    .with_options(options),
            )
            .unwrap();
        queue.answer("T1", "A1", "leave it", 2).unwrap();
        let took = claim_answer(repo, &queue, "T1", "A1", "confirm drop", 3).unwrap();
        assert_eq!(took.answer.map(|a| a.text).as_deref(), Some("confirm drop"));
        // The same words reuse the file.
        let same = claim_answer(repo, &queue, "T1", "A1", "confirm drop", 4).unwrap();
        assert_eq!(same.answer.map(|a| a.text).as_deref(), Some("confirm drop"));
        // Once the log holds an answer, a different one is refused and the file stays.
        ledger::commit(
            repo,
            &Actor::Engine,
            EventKind::AskAnswered {
                task: "T1".to_string(),
                ask: "A1".to_string(),
                answer: "confirm drop".to_string(),
            },
        )
        .unwrap();
        assert!(claim_answer(repo, &queue, "T1", "A1", "leave it", 5).is_err());
        let kept = queue.answer_of("T1", "A1").unwrap().unwrap();
        assert_eq!(kept.text, "confirm drop");
    }

    /// MS1: `land anyway` on a stuck-checks card and `start anyway` on a
    /// dropped-dependency card release a gate, so the bare token is not enough.
    #[test]
    fn answer_confirms_a_gate_releasing_answer() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path();
        let kinds = vec![
            EventKind::RunStarted {
                run_id: "r".to_string(),
                repo: repo.to_string_lossy().into_owned(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m1".to_string(),
            },
            EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "a task".to_string(),
                scope: vec![],
                acceptance: vec!["it works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
        ];
        for kind in kinds {
            ledger::commit(repo, &Actor::Engine, kind).unwrap();
        }
        assert!(answer_confirms(
            repo,
            "T1",
            "checks-stuck-abc123-1",
            "land anyway"
        ));
        assert!(answer_confirms(repo, "T1", "dep-dropped-A", "start anyway"));
        assert!(!answer_confirms(
            repo,
            "T1",
            "checks-stuck-abc123-1",
            "keep waiting"
        ));
    }

    /// A run with task `T1` and one proposal card on it.
    fn state_with(ask: &str, text: &str, options: &[&str]) -> RunState {
        let kinds = vec![
            EventKind::RunStarted {
                run_id: "r".to_string(),
                repo: "/tmp/repo".to_string(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m1".to_string(),
            },
            EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "a task".to_string(),
                scope: vec!["src".to_string()],
                acceptance: vec!["it works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
            EventKind::AskRaised {
                task: "T1".to_string(),
                ask: ask.to_string(),
                ask_kind: AskKind::Question,
                text: text.to_string(),
                options: options.iter().map(|o| (*o).to_string()).collect(),
                created_at_ms: 5,
                expires_at_ms: None,
            },
        ];
        let events: Vec<Event> = kinds
            .into_iter()
            .enumerate()
            .map(|(i, kind)| Event {
                seq: i as u64 + 1,
                at_ms: 1,
                actor: Actor::Engine,
                kind,
            })
            .collect();
        RunState::fold(&events).expect("fold")
    }

    #[test]
    fn confirming_a_drop_proposal_is_the_drop_with_the_cards_reason() {
        let state = state_with(
            "propose-drop-1",
            "T1: run `drop`?\nreason: stuck",
            &["confirm drop", "leave it"],
        );
        match proposal_of(&state, "T1", "propose-drop-1", "confirm drop").unwrap() {
            Some(Proposal::Event(EventKind::TaskDropped { task, reason })) => {
                assert_eq!(task, "T1");
                assert_eq!(reason, "stuck");
            }
            _ => panic!("a confirmed drop proposal is a drop"),
        }
    }

    #[test]
    fn leaving_it_or_typing_something_else_runs_nothing() {
        let state = state_with(
            "propose-drop-1",
            "T1: run `drop`?\nreason: stuck",
            &["confirm drop", "leave it"],
        );
        for answer in ["leave it", "yes", "confirm override x", "confirm drop now"] {
            assert!(
                proposal_of(&state, "T1", "propose-drop-1", answer)
                    .unwrap()
                    .is_none(),
                "{answer:?} must not run the verb"
            );
        }
    }

    #[test]
    fn an_override_proposal_carries_the_rule_the_card_offered() {
        let state = state_with(
            "propose-override-1",
            "T1: run `override r1`?\nreason: cosmetic",
            &["confirm override r1", "leave it"],
        );
        match proposal_of(&state, "T1", "propose-override-1", "confirm override r1").unwrap() {
            Some(Proposal::Event(EventKind::Override { rule, reason, .. })) => {
                assert_eq!(rule, "r1");
                assert_eq!(reason, "cosmetic");
            }
            _ => panic!("a confirmed override proposal is an override"),
        }
    }

    #[test]
    fn a_sync_proposal_is_run_as_a_verb_and_other_asks_are_not_proposals() {
        let state = state_with(
            "propose-sync-1",
            "T1: run `sync`?\nreason: base moved",
            &["confirm sync", "leave it"],
        );
        assert!(matches!(
            proposal_of(&state, "T1", "propose-sync-1", "confirm sync").unwrap(),
            Some(Proposal::Sync)
        ));
        assert!(
            proposal_of(&state, "T1", "scope-widen-1", "confirm drop")
                .unwrap()
                .is_none()
        );
    }

    /// A close proposal is the run's verb, so its confirmation is not an event
    /// this service can append: it is `shprd run close` in the person's own
    /// process, which is what
    /// [`answer_ask`] runs for [`Proposal::RunClose`].
    #[test]
    fn a_close_proposal_is_the_runs_close_and_nothing_else_runs_it() {
        let state = state_with(
            "propose-close-1",
            "T1: the run's work is done: run `run close`?\nreason: all landed\nthis ends the run \
             rather than the task, and a new run can start after it",
            &["confirm run close", "leave it"],
        );
        assert!(
            matches!(
                proposal_of(&state, "T1", "propose-close-1", "confirm run close").unwrap(),
                Some(Proposal::RunClose)
            ),
            "the close card's confirmation runs the run's close"
        );
        // Leaving it, or a confirmation that names something else, runs nothing.
        for answer in ["leave it", "confirm close", "confirm drop", "confirm run"] {
            assert!(
                proposal_of(&state, "T1", "propose-close-1", answer)
                    .unwrap()
                    .is_none(),
                "{answer:?} must not close the run"
            );
        }
        // The card's own words are the only ones that count: a free-typed
        // confirmation of a verb the card did not offer runs nothing.
        assert!(
            proposal_of(&state, "T1", "propose-drop-1", "confirm run close")
                .unwrap()
                .is_none()
        );
    }

    /// SHP-23: a person's answer to a question whose hook has exited (the worker's
    /// tab is gone) is still recorded in the log and the answer file, and a typed
    /// sentence that is no choice is refused with the choices named, not dropped.
    #[test]
    fn an_answer_to_an_orphaned_question_is_recorded() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path();
        let id = "1796901964372.93196.0";
        let options = vec!["Stale meeting_name".to_string(), "Another row".to_string()];
        for kind in [
            EventKind::RunStarted {
                run_id: "r".to_string(),
                repo: repo.to_string_lossy().into_owned(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m1".to_string(),
            },
            EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "a task".to_string(),
                scope: vec![],
                acceptance: vec!["it works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
            EventKind::AskRaised {
                task: "T1".to_string(),
                ask: id.to_string(),
                ask_kind: AskKind::Question,
                text: "which?".to_string(),
                options: options.clone(),
                created_at_ms: 1,
                expires_at_ms: Some(SystemClock.now_ms() + 600_000),
            },
        ] {
            // A run start is the person's; the rest is the worker's.
            let actor = if matches!(kind, EventKind::RunStarted { .. }) {
                Actor::Human
            } else {
                Actor::Agent {
                    id: "claude".into(),
                }
            };
            ledger::commit(repo, &actor, kind).unwrap();
        }
        let queue = shprd_core::ask::AskQueue::for_repo(repo);
        queue
            .raise(
                &shprd_core::ask::Ask::new(id, "T1", AskKind::Question, "which?", 1)
                    .with_options(options)
                    .expires_at(SystemClock.now_ms() + 600_000),
            )
            .unwrap();
        // The hook that raised it has exited: its pid is no process.
        queue.set_owner("T1", id, u32::MAX - 1).unwrap();
        let hub = Hub::new();
        let actor = Actor::Human;
        let ctx = Context {
            repo,
            actor: &actor,
            hub: &hub,
            after_write: None,
            engine: None,
            merge: None,
            id_prefix: String::new(),
            home: None,
        };
        let refused = answer_ask(&ctx, "T1", id, "it is probably the name").unwrap_err();
        assert!(
            refused.body.message.contains("Stale meeting_name"),
            "a refusal names the choices: {refused:?}"
        );
        assert!(queue.answer_of("T1", id).unwrap().is_none());
        answer_ask(&ctx, "T1", id, "Stale meeting_name").unwrap();
        let (state, _) = ledger::load(repo).unwrap();
        let record = &state.asks[&("T1".to_string(), id.to_string())];
        assert_eq!(
            record.answer.as_ref().map(|a| a.text.as_str()),
            Some("Stale meeting_name")
        );
        assert_eq!(
            queue
                .answer_of("T1", id)
                .unwrap()
                .map(|a| a.text)
                .as_deref(),
            Some("Stale meeting_name")
        );
        // The run brief reports the answer, and the next attempt's brief
        // carries it so the worker never asks it again.
        let (_, events) = ledger::load(repo).unwrap();
        let plain: Vec<shprd_core::event::Event> = events.iter().map(|e| (**e).clone()).collect();
        let run_brief = shprd_views::brief::brief(&state, &plain);
        assert!(
            run_brief.contains("the person answered \"Stale meeting_name\"")
                && !run_brief.contains("not answered yet"),
            "{run_brief}"
        );
        let task = &state.tasks["T1"];
        let asks: Vec<_> = state.asks.values().cloned().collect();
        let next = shprd_views::brief::task_brief_with_asks(
            &shprd_views::brief::BriefInput {
                task,
                run: "r",
                attempt: 2,
                agent: "claude",
                model: None,
                branch: "b",
                worktree: "/wt",
                skills: &[],
                gates: &[],
                archive: None,
                prompt: None,
                ask: shprd_views::brief::AskRoute::Hook,
                proof: false,
                settings: None,
                role: None,
                warnings: &[],
                program_line: None,
                reviewer_prompt: None,
            },
            &asks,
        );
        assert!(
            next.contains("which?") && next.contains("Stale meeting_name"),
            "{next}"
        );
    }

    /// Two different answers to one card sent together: the first stands in
    /// both the log and the answer file the hook reads.
    #[test]
    fn two_concurrent_answers_leave_the_log_and_the_hook_agreeing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path();
        for kind in [
            EventKind::RunStarted {
                run_id: "r".to_string(),
                repo: repo.to_string_lossy().into_owned(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m1".to_string(),
            },
            EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "a task".to_string(),
                scope: vec![],
                acceptance: vec!["it works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
            EventKind::AskRaised {
                task: "T1".to_string(),
                ask: "A1".to_string(),
                ask_kind: AskKind::Question,
                text: "which?".to_string(),
                options: Vec::new(),
                created_at_ms: 1,
                expires_at_ms: None,
            },
        ] {
            ledger::commit(repo, &Actor::Engine, kind).unwrap();
        }
        let queue = shprd_core::ask::AskQueue::for_repo(repo);
        queue
            .raise(&shprd_core::ask::Ask::new(
                "A1",
                "T1",
                AskKind::Question,
                "which?",
                1,
            ))
            .unwrap();
        let hub = Hub::new();
        let actor = Actor::Engine;
        // Deterministic part: while another answer holds the claim-and-commit
        // lock, a second one claims nothing, so it cannot replace a file whose
        // commit is still pending.
        {
            let held = ANSWER_LOCK.lock().unwrap();
            std::thread::scope(|scope| {
                let waiter = scope.spawn(|| {
                    let ctx = Context {
                        repo,
                        actor: &actor,
                        hub: &hub,
                        after_write: None,
                        engine: None,
                        merge: None,
                        id_prefix: String::new(),
                        home: None,
                    };
                    answer_ask(&ctx, "T1", "A1", "waiting").map(|_| ())
                });
                std::thread::sleep(std::time::Duration::from_millis(300));
                assert!(
                    queue.answer_of("T1", "A1").unwrap().is_none(),
                    "an answer behind the lock has claimed nothing yet"
                );
                drop(held);
                waiter.join().unwrap().unwrap();
            });
            assert_eq!(
                queue.answer_of("T1", "A1").unwrap().unwrap().text,
                "waiting"
            );
        }
        {
            std::thread::scope(|scope| {
                for word in ["alpha", "beta", "gamma", "delta"] {
                    let (hub, actor) = (&hub, &actor);
                    scope.spawn(move || {
                        let ctx = Context {
                            repo,
                            actor,
                            hub,
                            after_write: None,
                            engine: None,
                            merge: None,
                            id_prefix: String::new(),
                            home: None,
                        };
                        let _ = answer_ask(&ctx, "T1", "A1", word);
                    });
                }
            });
        }
        let (state, _) = ledger::load(repo).unwrap();
        let logged = state
            .asks
            .get(&("T1".to_string(), "A1".to_string()))
            .and_then(|r| r.answer.as_ref())
            .map(|a| a.text.clone())
            .unwrap();
        let hook = queue.answer_of("T1", "A1").unwrap().unwrap().text;
        assert_eq!(logged, hook, "the log and the hook agree");
        assert_eq!(logged, "waiting", "the first answer stands");
    }
}
