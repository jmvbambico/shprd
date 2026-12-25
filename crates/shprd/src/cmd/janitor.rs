//! `shprd janitor` and `shprd restore`: the archive-aware cleanup verbs.
//!
//! The plan comes from [`shprd_git::janitor::plan`], which reads only the run's
//! own ledger. `--apply` runs it and appends one `resource` event per step that
//! succeeded, through the same check-then-append path every other verb uses.
//! A dry run writes nothing at all, so it takes no lock either.
//!
//! `--apply` deletes the run's branches and worktrees, which `land`, `sync`,
//! `gate` and `approve` read, so it takes the run's integration lock first and
//! plans and executes while holding it: a worktree removed under a gate is a
//! failure that reads like a broken tree.
//!
//! A run's review packet folder is shprd's own directory, at
//! `<home>/.shprd/reviews/<run>`, and it is spent once the run has finished.
//! `--apply` copies it aside, deletes it, and records the removal: the folder's
//! path comes from the layout and the run id rather than from a ledger record,
//! so a folder no earlier record ever held is cleaned all the same, and its
//! removal is the audit trail the log keeps.

use std::path::Path;

use anyhow::anyhow;
use serde_json::json;
use shprd_core::event::{EventKind, ResourceAction, ResourceKind};
use shprd_core::log::{Clock, SystemClock};
use shprd_core::state::RunState;

use crate::cli::{JanitorArgs, RestoreArgs};
use crate::cmd::emit;
use crate::cmd::run_lock;
use crate::ctx::{CliError, Ctx, resolve_home, resolve_layout};
use shprd_core::config::{self as config, Config};
use shprd_git::archive;
use shprd_git::janitor;
use shprd_git::sweep;
use shprd_git::worktree::{self, Layout};

/// Runs `shprd janitor`: print the plan, or apply it.
pub fn plan_verb(
    ctx: &Ctx,
    args: &JanitorArgs,
    home: Option<&std::path::Path>,
) -> Result<(), CliError> {
    let (_config, layout) = config_and_layout(ctx, home)?;
    let archive_days = match args.archive_days {
        Some(days) => days,
        None => settings_archive_days(ctx, home)?,
    };
    if args.closed_runs {
        return closed_runs_verb(ctx, args, &layout, home);
    }
    if args.history {
        return history_verb(ctx, args, &layout, home);
    }
    let (state, events) = ctx.load()?;
    // A plan without a run would be empty; say so instead of printing nothing.
    let run = run_id(&state)?;
    let now_ms = SystemClock.now_ms();
    let repo_name = crate::cmd::land::repo_name(ctx)?;
    let free_build = settings_free_build(ctx, home)?;
    if !args.apply {
        let mut actions = janitor::plan(&state, &events, &layout, now_ms, archive_days);
        actions.extend(janitor::scan(
            &ctx.root, &layout, &repo_name, &state, free_build,
        ));
        print_plan(ctx, &actions);
        return Ok(());
    }

    // Held from the plan to the last executed action: a gate or a cherry-pick
    // may not read a worktree this run is about to delete, and the plan must
    // not list something another verb has already moved.
    let home = resolve_home(home)?;
    let _lock = run_lock::lock_run_in(&home, &ctx.root, &repo_name, &run)?;
    // The plan is made from the ledger as it is under the lock, not from the
    // copy read before waiting for it.
    let (state, events) = ctx.load()?;
    let mut actions = janitor::plan(&state, &events, &layout, now_ms, archive_days);
    actions.extend(janitor::scan(
        &ctx.root, &layout, &repo_name, &state, free_build,
    ));
    let outcomes = janitor::execute(&ctx.root, &layout, &actions);
    let mut failures = 0u32;
    for outcome in &outcomes {
        match &outcome.result {
            // One action's events (an archive ref and the branch it archived)
            // are written together.
            Ok(kinds) => {
                // A failed record must not stop the rest: the git change is
                // already made, and the later actions' records still count.
                match ctx.commit_batch(kinds.clone()) {
                    Ok(events) => {
                        for event in events {
                            if let Err(err) = emit(ctx, &event) {
                                failures = failures.saturating_add(1);
                                eprintln!("error: {}: {err}", outcome.action.describe());
                            }
                        }
                    }
                    Err(err) => {
                        failures = failures.saturating_add(1);
                        eprintln!(
                            "error: {}: recording failed: {err}",
                            outcome.action.describe()
                        );
                    }
                }
            }
            // A deliberate keep is a note, not a failure.
            Err(err) if outcome.kept => {
                eprintln!("kept: {}: {err}", outcome.action.describe());
            }
            Err(err) => {
                failures = failures.saturating_add(1);
                eprintln!("error: {}: {err}", outcome.action.describe());
            }
        }
    }
    let freed = janitor::freed_bytes(&outcomes);
    if freed > 0 {
        if ctx.json {
            println!("{}", json!({ "freed_bytes": freed }));
        } else {
            println!("freed {}", janitor::human_size(freed));
        }
    }
    if failures > 0 {
        return Err(CliError::other(anyhow!(
            "{failures} janitor action(s) failed; the rest were applied"
        )));
    }
    Ok(())
}

/// `shprd janitor --history`: lists, or with `--apply` deletes, the session
/// history the agent programs kept for the folders of tasks that landed or were
/// dropped. It is the one-time sweep the service also runs by itself, on demand.
fn history_verb(
    ctx: &Ctx,
    args: &JanitorArgs,
    layout: &Layout,
    home: Option<&Path>,
) -> Result<(), CliError> {
    let home = resolve_home(home)?;
    let loaded = shprd_core::settings::Loaded::read(&home, Some(&ctx.root))
        .map_err(|err| CliError::other(anyhow!(err).context("loading the settings")))?;
    if !loaded.resolve(None).tasks().clear_history {
        println!("tasks.clear_history is off: no agent history is deleted");
        return Ok(());
    }
    let specs = crate::ctx::resolve_data_dir()
        .harness_specs()
        .map_err(|err| CliError::other(anyhow!(err).context("reading the harness definitions")))?;
    let history = shprd_server::history::HarnessHistory {
        specs,
        roots: crate::cmd::tick::agent_roots(&home),
        quiet: shprd_server::history::QUIET,
    };
    let (state, _) = ctx.load()?;
    let repo_name = crate::cmd::land::repo_name(ctx)?;
    let open = shprd_git::history::spent_tasks(&state);
    let folders: Vec<(Option<String>, std::path::PathBuf)> = shprd_server::history::sweep_folders(
        layout,
        &ctx.root,
        &repo_name,
        &state,
        &open,
        &std::collections::BTreeSet::new(),
    )
    .into_iter()
    .map(|swept| (swept.task, swept.folder))
    .collect();
    if !args.apply {
        let dirs: Vec<std::path::PathBuf> = folders.iter().map(|(_, dir)| dir.clone()).collect();
        let found = shprd_agents::history::find(&history.specs, &history.roots, &dirs);
        let lines: Vec<String> = found.iter().map(|item| item.describe()).collect();
        if ctx.json {
            println!("{}", json!({ "history": lines }));
        } else if lines.is_empty() {
            println!("no agent history of finished tasks to delete");
        } else {
            for line in &lines {
                println!("delete {line}");
            }
        }
        return Ok(());
    }
    let repo = run_id(&state).ok().map(|_| ctx.root.clone());
    let _lock = match repo {
        Some(_) => Some(run_lock::lock_run_in(
            &home,
            &ctx.root,
            &repo_name,
            &run_id(&state)?,
        )?),
        None => None,
    };
    let pass = history.clear(layout, &repo_name, &folders);
    let (mut deleted, mut failures) = (0u32, 0u32);
    for cleared in &pass.cleared {
        match (&cleared.result, cleared.event()) {
            (Ok(()), Some(event)) => {
                deleted = deleted.saturating_add(1);
                if let Err(err) = ctx.commit_batch(vec![event]).map(|events| {
                    for event in events {
                        let _ = emit(ctx, &event);
                    }
                }) {
                    failures = failures.saturating_add(1);
                    eprintln!(
                        "error: {}: recording failed: {err}",
                        cleared.found.describe()
                    );
                }
            }
            (Err(err), _) => {
                failures = failures.saturating_add(1);
                eprintln!("error: {}: {err}", cleared.found.describe());
            }
            _ => {}
        }
    }
    if ctx.json {
        println!("{}", json!({ "deleted": deleted, "failed": failures }));
    } else {
        println!("deleted {deleted} piece(s) of agent history");
    }
    if failures > 0 {
        return Err(CliError::other(anyhow!(
            "{failures} history deletion(s) failed; the rest were applied"
        )));
    }
    Ok(())
}

/// The closed runs of this repository, from `.shprd/runs/*.jsonl` and from a
/// finished log that was not archived. The open run is never one of them.
/// Returns the runs and a note for each ledger that could not be read.
pub fn closed_runs(ctx: &Ctx) -> (Vec<sweep::ClosedRun>, Vec<String>) {
    use shprd_core::log::EventLog;

    let mut runs: Vec<sweep::ClosedRun> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut take = |path: &Path, finished_only: bool| match EventLog::load(path) {
        Ok(snapshot) => {
            let Ok(state) = snapshot.state() else { return };
            if finished_only && !state.finished {
                return;
            }
            if let Some(run) = sweep::ClosedRun::from_state(state)
                && seen.insert(run.run_id.clone())
            {
                runs.push(run);
            }
        }
        Err(err) => notes.push(format!("{}: ledger unreadable ({err})", path.display())),
    };
    if ctx.log_path.exists() {
        take(&ctx.log_path, true);
    }
    let dir = ctx.root.join(".shprd").join("runs");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    files.sort();
    for path in files {
        take(&path, false);
    }
    (runs, notes)
}

/// The forge the sweep asks for merged pull requests: `gh`, pinned to the
/// repository's account and sharing the service's cache and rate-limit back-off.
fn sweep_forge(ctx: &Ctx, home: Option<&Path>) -> Box<dyn shprd_git::forge::Forge> {
    let gh_user = resolve_home(home)
        .map(|home| crate::cmd::land::gh_user(&home, &ctx.root))
        .unwrap_or_default();
    Box::new(shprd_git::forge_cache::CachingForge::new(
        shprd_git::forge::GhForge::new(&ctx.root).with_user(&gh_user),
        shprd_git::forge_cache::shared_cache(&ctx.root),
    ))
}

/// Sweeps the run that just closed when `tasks.auto_clean` is on: everything of
/// it that landed (worktrees, local and origin branches) is removed, the rest
/// is listed and kept. Best effort: the run is already closed and archived, so a
/// failure here is printed, never returned.
pub fn sweep_closed_run(ctx: &Ctx, home: Option<&Path>, state: &RunState) {
    use shprd_core::settings::Loaded;

    let Ok(home) = resolve_home(home) else { return };
    let Ok(loaded) = Loaded::read(&home, Some(&ctx.root)) else {
        return;
    };
    if !loaded.resolve(None).tasks().auto_clean {
        return;
    }
    let Some(run) = sweep::ClosedRun::from_state(state) else {
        return;
    };
    let Ok(layout) = resolve_layout(Some(&home), &ctx.root) else {
        return;
    };
    let Ok(repo_name) = crate::cmd::land::repo_name(ctx) else {
        return;
    };
    let runs = [run];
    let forge = sweep_forge(ctx, Some(home.as_path()));
    let steps = sweep::plan_closed_runs(
        &ctx.root,
        &layout,
        &repo_name,
        &runs,
        true,
        Some(forge.as_ref()),
    );
    for outcome in sweep::apply(&ctx.root, &layout, &runs, &steps) {
        if let Err(err) = outcome.result {
            eprintln!("could not clean up: {}: {err}", outcome.step.describe());
        }
    }
    if !ctx.json {
        for step in steps.iter().filter(|step| !step.remove) {
            println!("{}", step.describe());
        }
    }
}

/// Deletes the shared build cache (`tasks.build_cache`) of the run that just
/// ended, however it ended: it holds no work, only compiler output. Best
/// effort: a failure is printed, never returned.
pub fn remove_run_build_cache(ctx: &Ctx, home: Option<&Path>, state: &RunState) {
    let Some(run) = state.run.as_ref() else {
        return;
    };
    let Ok(layout) = resolve_layout(home, &ctx.root) else {
        return;
    };
    let Ok(repo_name) = crate::cmd::land::repo_name(ctx) else {
        return;
    };
    match shprd_git::build_cache::remove_run(&layout, &repo_name, &run.run_id) {
        Ok(0) => {}
        Ok(bytes) => {
            if !ctx.json {
                println!(
                    "removed the run's shared build cache ({})",
                    shprd_git::janitor::human_size(bytes)
                );
            }
        }
        Err(err) => eprintln!("could not remove the run's shared build cache: {err}"),
    }
}

/// `shprd janitor --closed-runs`: plan, or with `--apply` carry out, the sweep
/// of what landed in runs that are over.
fn closed_runs_verb(
    ctx: &Ctx,
    args: &JanitorArgs,
    layout: &Layout,
    home: Option<&Path>,
) -> Result<(), CliError> {
    let repo_name = crate::cmd::land::repo_name(ctx)?;
    let (runs, notes) = closed_runs(ctx);
    let forge = sweep_forge(ctx, home);
    let steps = sweep::plan_closed_runs(
        &ctx.root,
        layout,
        &repo_name,
        &runs,
        true,
        Some(forge.as_ref()),
    );
    let outcomes = if args.apply {
        sweep::apply(&ctx.root, layout, &runs, &steps)
    } else {
        Vec::new()
    };
    if ctx.json {
        let lines: Vec<serde_json::Value> = steps
            .iter()
            .map(|step| {
                json!({
                    "run": step.run, "kind": step.kind.label(), "name": step.name,
                    "action": if step.remove { "remove" } else { "keep" },
                    "reason": step.reason,
                })
            })
            .collect();
        println!("{}", json!({ "plan": lines, "notes": notes }));
    } else {
        for note in &notes {
            println!("skipped {note}");
        }
        for step in &steps {
            if step.remove {
                println!("would {}", step.describe());
            } else {
                println!("{}", step.describe());
            }
        }
        if steps.is_empty() {
            println!("nothing to clean up");
        }
    }
    let mut failures = 0u32;
    for outcome in &outcomes {
        match &outcome.result {
            Ok(()) => println!("removed {}", outcome.step.describe()),
            Err(err) => {
                failures = failures.saturating_add(1);
                eprintln!("error: {}: {err}", outcome.step.describe());
            }
        }
    }
    if failures > 0 {
        return Err(CliError::other(anyhow!(
            "{failures} sweep step(s) failed; the rest were applied"
        )));
    }
    Ok(())
}

/// Runs `shprd restore <task>`: recreate the branch from its archive ref.
///
/// The ledger is checked before git: a restore that would not be recorded must
/// not create a branch at all. If appending the record then fails, the branch
/// this call just made is deleted again, so the branch and the ledger never
/// disagree.
pub fn restore_verb(
    ctx: &Ctx,
    args: &RestoreArgs,
    home: Option<&std::path::Path>,
) -> Result<(), CliError> {
    let (_config, layout) = config_and_layout(ctx, home)?;
    let state = ctx.state()?;
    let run = match &args.run {
        Some(run) => run.clone(),
        None => run_id(&state)?,
    };
    let kind = EventKind::Resource {
        action: ResourceAction::Created,
        kind: ResourceKind::Branch,
        name: layout.branch_name(&run, &args.task),
        task: Some(args.task.clone()),
    };
    ctx.check(&kind)?;
    let branch = archive::restore(&ctx.root, &layout, &run, &args.task)
        .map_err(|err| CliError::other(anyhow!(err).context("restoring the archived branch")))?;
    let event = match ctx.commit(kind) {
        Ok(event) => event,
        Err(err) => {
            let name = &branch;
            if let Err(undo) = worktree::delete_branch(&ctx.root, &layout, name) {
                return Err(CliError::other(anyhow!(err).context(format!(
                    "and the branch it created could not be removed: {undo}"
                ))));
            }
            return Err(err);
        }
    };
    emit(ctx, &event)
}

/// Whether `tasks.free_build` is on: a passed task's build output is then part
/// of the janitor's plan.
fn settings_free_build(ctx: &Ctx, home: Option<&Path>) -> Result<bool, CliError> {
    let home = resolve_home(home)?;
    let loaded = shprd_core::settings::Loaded::read(&home, Some(&ctx.root))
        .map_err(|err| CliError::other(anyhow!(err).context("loading the settings")))?;
    Ok(loaded.resolve(None).tasks().free_build)
}

/// Days a done task waits before the janitor archives it: `tasks.archive_after`
/// as the settings resolve it (the old `[janitor] archive_days` is its lowest
/// layer), where `0` means never.
fn settings_archive_days(ctx: &Ctx, home: Option<&Path>) -> Result<u32, CliError> {
    use shprd_core::settings::{Key, Source, TaskKey};

    let home = resolve_home(home)?;
    let loaded = shprd_core::settings::Loaded::read(&home, Some(&ctx.root))
        .map_err(|err| CliError::other(anyhow!(err).context("loading the settings")))?;
    let resolved = loaded.resolve(None);
    let named = resolved
        .get(&Key::Task(TaskKey::ArchiveAfter))
        .is_some_and(|sourced| sourced.source != Source::BuiltIn);
    // A repository's own `config.toml` is not a settings layer, so it answers
    // only where no settings layer names the key.
    let days = if named {
        resolved.tasks().archive_after
    } else {
        config_and_layout(ctx, Some(&home))?.0.janitor.archive_days
    };
    Ok(match days {
        0 => u32::MAX,
        days => days,
    })
}

/// The resolved config and the layout its janitor settings describe.
///
/// The global file is `<home>/.config/shprd/config.toml`, the repo file is
/// `<repo>/.shprd/config.toml`, and the repo file wins.
fn config_and_layout(ctx: &Ctx, home: Option<&Path>) -> Result<(Config, Layout), CliError> {
    let home = resolve_home(home)?;
    let global = home.join(".config").join("shprd").join("config.toml");
    let repo = ctx.root.join(".shprd").join("config.toml");
    let loaded = config::load(Some(&global), Some(&repo))
        .map_err(|err| CliError::other(anyhow!(err).context("loading the config")))?;
    let layout = resolve_layout(Some(&home), &ctx.root)?;
    Ok((loaded, layout))
}

/// The run id the plan is about.
fn run_id(state: &RunState) -> Result<String, CliError> {
    match &state.run {
        Some(info) => Ok(info.run_id.clone()),
        None => Err(CliError::other(anyhow!(
            "no run in the log: start one with `shprd run start`"
        ))),
    }
}

/// Prints the plan, one line per step, and nothing else.
fn print_plan(ctx: &Ctx, actions: &[janitor::Action]) {
    if ctx.json {
        let lines: Vec<String> = actions.iter().map(|action| action.describe()).collect();
        println!("{}", json!({ "plan": lines }));
        return;
    }
    for action in actions {
        println!("would {}", action.describe());
    }
    if actions.is_empty() {
        println!("nothing to clean up");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use shprd_core::event::Actor;

    /// A temporary repo root and home, with a log the janitor can read.
    struct Fixture {
        _temp: tempfile::TempDir,
        ctx: Ctx,
        home: PathBuf,
    }

    impl Fixture {
        fn new() -> Fixture {
            let temp = match tempfile::tempdir() {
                Ok(temp) => temp,
                Err(err) => panic!("tempdir: {err}"),
            };
            let root = temp.path().join("repo");
            if let Err(err) = std::fs::create_dir_all(&root) {
                panic!("mkdir {}: {err}", root.display());
            }
            let ctx = Ctx::new(root, Actor::Engine, false, true);
            Fixture {
                home: temp.path().to_path_buf(),
                _temp: temp,
                ctx,
            }
        }

        /// Appends one event the way every writing verb does.
        fn commit(&self, kind: EventKind) {
            if let Err(err) = self.ctx.commit(kind) {
                panic!("commit: {err}");
            }
        }

        fn start(&self) {
            self.commit(EventKind::RunStarted {
                run_id: "r1".to_string(),
                repo: self.ctx.root.display().to_string(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m1".to_string(),
            });
        }

        fn merge(&self) {
            self.commit(EventKind::PrOpened {
                number: 7,
                url: "https://example.invalid/pr/7".to_string(),
                head: "shprd/r1/int".to_string(),
            });
            self.commit(EventKind::PrMerged {
                number: 7,
                head: "abc1234".to_string(),
            });
        }

        /// Ends the run as a human: the engine may not finish one.
        fn finish(&self) {
            let human = Ctx::new(self.ctx.root.clone(), Actor::Human, false, true);
            if let Err(err) = human.commit(EventKind::RunFinished {
                abandoned: Vec::new(),
            }) {
                panic!("commit: {err}");
            }
        }

        /// The layout the run's records are keyed by.
        fn layout(&self) -> shprd_git::worktree::Layout {
            shprd_git::worktree::Layout::from_settings(&self.home, &self.ctx.root)
        }

        /// The folder holding run `r1`'s packets, with one packet in it.
        fn packets(&self) -> PathBuf {
            let dir = self.layout().reviews_root().join("r1");
            let packet = dir.join("T1-a1");
            if let Err(err) = std::fs::create_dir_all(&packet) {
                panic!("mkdir {}: {err}", packet.display());
            }
            if let Err(err) = std::fs::write(packet.join("findings.json"), "{}") {
                panic!("write findings: {err}");
            }
            dir
        }

        fn archived(&self) -> PathBuf {
            // The archive carries the same repository key the packets do.
            match self.layout().repo_key() {
                Some(key) => self
                    .home
                    .join(".shprd")
                    .join("archive")
                    .join("reviews")
                    .join(key)
                    .join("r1"),
                None => self
                    .home
                    .join(".shprd")
                    .join("archive")
                    .join("reviews")
                    .join("r1"),
            }
        }

        fn apply(&self) {
            let args = JanitorArgs {
                apply: true,
                archive_days: None,
                closed_runs: false,
                history: false,
            };
            if let Err(err) = plan_verb(&self.ctx, &args, Some(&self.home)) {
                panic!("apply: {err}");
            }
        }

        fn dry_run(&self) {
            let args = JanitorArgs {
                apply: false,
                archive_days: None,
                closed_runs: false,
                history: false,
            };
            if let Err(err) = plan_verb(&self.ctx, &args, Some(&self.home)) {
                panic!("dry run: {err}");
            }
        }

        /// The resource events the log currently holds.
        fn resource_events(&self) -> Vec<EventKind> {
            let events = match self.ctx.load() {
                Ok((_, events)) => events,
                Err(err) => panic!("load: {err}"),
            };
            events
                .iter()
                .map(|event| event.kind.clone())
                .filter(|kind| matches!(kind, EventKind::Resource { .. }))
                .collect()
        }

        /// Adds `T1`, spawns it, records the worktree and branch it holds, then
        /// drops it — the state a dropped task leaves behind.
        fn dropped_task(&self) -> (PathBuf, String) {
            let layout = Layout::default_for_home(&self.home);
            let worktree = layout.path("repo", "r1", "T1");
            let branch = "shprd/r1/T1".to_string();
            self.commit(EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "a task".to_string(),
                scope: vec!["a.txt".to_string()],
                acceptance: vec!["it works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            });
            self.commit(EventKind::Spawned {
                task: "T1".to_string(),
                attempt: 1,
                agent: "w1".to_string(),
                model: None,
                worktree: worktree.display().to_string(),
                branch: branch.clone(),
            });
            self.commit(EventKind::Resource {
                action: ResourceAction::Created,
                kind: ResourceKind::Worktree,
                name: worktree.display().to_string(),
                task: Some("T1".to_string()),
            });
            self.commit(EventKind::Resource {
                action: ResourceAction::Created,
                kind: ResourceKind::Branch,
                name: branch.clone(),
                task: Some("T1".to_string()),
            });
            let human = Ctx::new(self.ctx.root.clone(), Actor::Human, false, true);
            if let Err(err) = human.commit(EventKind::TaskDropped {
                task: "T1".to_string(),
                reason: "the human changed their mind".to_string(),
            }) {
                panic!("commit: {err}");
            }
            (worktree, branch)
        }

        /// The whole log, so a test can tell a dry run wrote nothing.
        fn log_text(&self) -> String {
            match std::fs::read_to_string(&self.ctx.log_path) {
                Ok(text) => text,
                Err(err) => panic!("read log: {err}"),
            }
        }
    }

    /// Runs git in `dir`, panicking on failure.
    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap_or_else(|err| panic!("git {args:?}: {err}"));
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn closed_runs_prints_the_plan_and_only_apply_deletes() {
        let fixture = Fixture::new();
        let root = fixture.ctx.root.clone();
        let origin = fixture.home.join("origin.git");
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.email", "t@example.invalid"]);
        git(&root, &["config", "user.name", "shprd test"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        git(&root, &["commit", "-q", "--allow-empty", "-m", "seed"]);
        git(
            &fixture.home,
            &["init", "-q", "--bare", &origin.display().to_string()],
        );
        git(
            &root,
            &["remote", "add", "origin", &origin.display().to_string()],
        );
        // T1 has nothing of its own (landed); T2 holds a commit nobody merged.
        git(&root, &["branch", "integration/m1", "main"]);
        git(&root, &["branch", "shprd/r1/T1", "main"]);
        git(&root, &["checkout", "-q", "-b", "shprd/r1/T2", "main"]);
        if let Err(err) = std::fs::write(root.join("t2.txt"), "work\n") {
            panic!("write: {err}");
        }
        git(&root, &["add", "t2.txt"]);
        git(&root, &["commit", "-q", "-m", "unmerged"]);
        git(&root, &["checkout", "-q", "main"]);
        git(
            &root,
            &[
                "push",
                "-q",
                "origin",
                "main",
                "integration/m1",
                "shprd/r1/T1",
                "shprd/r1/T2",
            ],
        );
        fixture.start();
        fixture.finish();
        if let Err(err) = crate::cmd::run::archive_log(&fixture.ctx, "r1") {
            panic!("archive: {err}");
        }
        let verb = |apply: bool| {
            let args = JanitorArgs {
                apply,
                archive_days: None,
                closed_runs: true,
                history: false,
            };
            if let Err(err) = plan_verb(&fixture.ctx, &args, Some(&fixture.home)) {
                panic!("closed-runs: {err}");
            }
        };
        let heads = |dir: &Path| git(dir, &["for-each-ref", "--format=%(refname:short)"]);

        verb(false);
        assert!(
            heads(&root).contains("shprd/r1/T1"),
            "a plan deletes nothing"
        );
        assert!(
            heads(&origin).contains("shprd/r1/T1"),
            "a plan deletes nothing"
        );

        verb(true);
        let (local, remote) = (heads(&root), heads(&origin));
        assert!(!local.contains("shprd/r1/T1") && !remote.contains("shprd/r1/T1"));
        assert!(local.contains("shprd/r1/T2") && remote.contains("shprd/r1/T2"));
        assert!(local.contains("integration/m1") && remote.contains("integration/m1"));
    }

    /// An apply deletes the run's worktrees and branches, so it waits for the
    /// run's integration lock instead of pulling a worktree out from under a
    /// verb that is reading it.
    #[test]
    fn an_apply_waits_for_the_runs_integration_lock() {
        use std::sync::mpsc;
        use std::time::Duration;

        let fixture = Fixture::new();
        fixture.start();
        let held = match run_lock::lock_run_in(&fixture.home, &fixture.ctx.root, "repo", "r1") {
            Ok(lock) => lock,
            Err(err) => panic!("the first lock: {err}"),
        };
        let (tx, rx) = mpsc::channel();
        let root = fixture.ctx.root.clone();
        let home = fixture.home.clone();
        let waiting = std::thread::spawn(move || {
            let ctx = Ctx::new(root, Actor::Engine, false, true);
            let args = JanitorArgs {
                apply: true,
                archive_days: None,
                closed_runs: false,
                history: false,
            };
            let _ = tx.send(plan_verb(&ctx, &args, Some(&home)).is_ok());
        });
        match rx.recv_timeout(Duration::from_millis(300)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            other => panic!("the apply did not wait for the lock: {other:?}"),
        }
        drop(held);
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(true) => {}
            other => panic!("the apply never got the lock: {other:?}"),
        }
        if let Err(err) = waiting.join() {
            panic!("the waiting thread panicked: {err:?}");
        }
    }

    /// Writes the person's settings file into the fixture's home.
    fn write_settings(fixture: &Fixture, text: &str) {
        let dir = fixture.home.join(".config").join("shprd");
        if let Err(err) = std::fs::create_dir_all(&dir) {
            panic!("mkdir {}: {err}", dir.display());
        }
        if let Err(err) = std::fs::write(dir.join("settings.toml"), text) {
            panic!("write settings: {err}");
        }
    }

    #[test]
    fn tasks_archive_after_sets_how_long_the_janitor_waits() {
        let fixture = Fixture::new();
        let days =
            |fixture: &Fixture| match settings_archive_days(&fixture.ctx, Some(&fixture.home)) {
                Ok(days) => days,
                Err(err) => panic!("days: {err}"),
            };
        assert_eq!(days(&fixture), 14, "unset, the built-in fortnight");
        write_settings(&fixture, "version = 1\n[tasks]\narchive_after = 30\n");
        assert_eq!(days(&fixture), 30);
        write_settings(&fixture, "version = 1\n[tasks]\narchive_after = 0\n");
        assert_eq!(days(&fixture), u32::MAX, "0 means never");
    }

    #[test]
    fn tasks_archive_namespace_decides_which_branches_the_janitor_owns() {
        let fixture = Fixture::new();
        fixture.start();
        let (_worktree, branch) = fixture.dropped_task();
        let (state, events) = match fixture.ctx.load() {
            Ok(loaded) => loaded,
            Err(err) => panic!("load: {err}"),
        };
        let deletes = |fixture: &Fixture| -> bool {
            let (_, layout) = match config_and_layout(&fixture.ctx, Some(&fixture.home)) {
                Ok(pair) => pair,
                Err(err) => panic!("layout: {err}"),
            };
            janitor::plan(&state, &events, &layout, 0, 30)
                .iter()
                .any(|action| action.describe() == format!("delete branch T1: {branch}"))
        };
        assert!(
            deletes(&fixture),
            "by default the shprd/ branch is the janitor's"
        );
        write_settings(
            &fixture,
            "version = 1\n[tasks]\narchive_namespace = \"other/\"\n",
        );
        assert!(
            !deletes(&fixture),
            "under another namespace the shprd/ branch is no longer the janitor's to delete"
        );
    }

    #[test]
    fn a_dropped_task_is_archived_before_its_worktree_and_branch_go() {
        // A human dropped T1: nobody will push its branch, so it is spent like
        // an integrated one. The archive comes first, so whatever the task did
        // is still recoverable with `shprd restore`.
        let fixture = Fixture::new();
        fixture.start();
        let (worktree, branch) = fixture.dropped_task();
        let (state, events) = match fixture.ctx.load() {
            Ok(loaded) => loaded,
            Err(err) => panic!("load: {err}"),
        };
        let layout = Layout::default_for_home(&fixture.home);
        let described: Vec<String> = janitor::plan(&state, &events, &layout, 0, 30)
            .iter()
            .map(janitor::Action::describe)
            .collect();

        // The task's branch is attempt 1's, so its archive ref says so.
        let archive = format!("archive T1: {branch} -> refs/shprd/archive/r1/T1-a1");
        let remove = format!("remove worktree T1: {}", worktree.display());
        let delete = format!("delete branch T1: {branch}");
        assert_eq!(
            described,
            vec![archive.clone(), remove.clone(), delete.clone()],
            "one dropped task: archive, then its worktree, then its branch"
        );
    }

    #[test]
    fn a_dry_run_lists_review_packets_and_writes_nothing() {
        let fixture = Fixture::new();
        fixture.start();
        let dir = fixture.packets();
        // Never adopted: the run finished without an earlier apply, so nothing
        // recorded the folder, and a finished run can record no creation. The
        // dry run has to list the folder from the layout alone, without
        // recording it.
        fixture.finish();
        let before = fixture.log_text();

        fixture.dry_run();
        assert_eq!(fixture.log_text(), before, "a dry run writes nothing");
        assert!(
            dir.join("T1-a1/findings.json").is_file(),
            "the folder stays"
        );
        assert!(!fixture.archived().exists(), "nothing is archived");

        // The same plan the dry run printed names the folder it would archive.
        let (state, events) = match fixture.ctx.load() {
            Ok(loaded) => loaded,
            Err(err) => panic!("load: {err}"),
        };
        let layout = fixture.layout();
        let actions = janitor::plan(&state, &events, &layout, 0, 30);
        assert!(
            actions.iter().any(|action| matches!(
                action,
                janitor::Action::ArchiveReviewPackets { dir: planned, .. } if planned == &dir
            )),
            "the dry run must list the folder: {actions:?}"
        );
        assert!(
            actions
                .iter()
                .map(|action| action.describe())
                .any(|line| line == format!("archive review packets r1: {}", dir.display())),
            "the dry run must print the folder: {actions:?}"
        );
    }

    #[test]
    fn apply_archives_then_removes_review_packets_and_records_the_removal() {
        let fixture = Fixture::new();
        fixture.start();
        let dir = fixture.packets();
        fixture.finish();

        fixture.apply();
        assert!(!dir.exists(), "the folder must be gone");
        assert!(
            fixture.archived().join("T1-a1/findings.json").is_file(),
            "the packets must survive in the archive"
        );
        let removed = fixture.resource_events().into_iter().any(|kind| {
            matches!(
                kind,
                EventKind::Resource {
                    action: ResourceAction::Removed,
                    kind: ResourceKind::ReviewPackets,
                    ref name,
                    task: None,
                } if name == &dir.display().to_string()
            )
        });
        assert!(removed, "the removal must be in the ledger");
    }

    #[test]
    fn apply_keeps_and_records_nothing_for_a_run_that_has_not_finished() {
        let fixture = Fixture::new();
        fixture.start();
        let dir = fixture.packets();
        fixture.merge();

        // Packets feed the pull request body and the review gate, so a run
        // that has not finished keeps them — merged or not — and an apply
        // records no removal for them.
        fixture.apply();
        assert!(
            dir.join("T1-a1/findings.json").is_file(),
            "an unfinished run keeps its packets"
        );
        assert!(!fixture.archived().exists(), "nothing may be archived yet");
        assert!(
            fixture.resource_events().is_empty(),
            "nothing was removed, so nothing is recorded: {:?}",
            fixture.resource_events()
        );
    }

    #[test]
    fn apply_cleans_the_review_packets_of_a_run_finished_before_any_earlier_apply() {
        let fixture = Fixture::new();
        fixture.start();
        let dir = fixture.packets();
        // The run finished without an earlier apply, so nothing recorded the
        // folder and, once finished, it never can. The apply must still archive
        // the folder, remove it, and record that removal: a cleanup the log
        // cannot show is a cleanup nobody can audit.
        fixture.finish();

        fixture.apply();
        assert!(!dir.exists(), "the folder must be gone");
        assert!(
            fixture.archived().join("T1-a1/findings.json").is_file(),
            "the packets must survive in the archive"
        );
        let removed = fixture.resource_events().into_iter().any(|kind| {
            matches!(
                kind,
                EventKind::Resource {
                    action: ResourceAction::Removed,
                    kind: ResourceKind::ReviewPackets,
                    ref name,
                    task: None,
                } if name == &dir.display().to_string()
            )
        });
        assert!(
            removed,
            "the removal of a folder the ledger never held must still be recorded"
        );

        // The log still folds, which is what makes the record usable at all.
        let state = match fixture.ctx.state() {
            Ok(state) => state,
            Err(err) => panic!("the recorded removal must fold: {err}"),
        };
        assert!(state.finished, "the run is still finished");
    }

    #[test]
    fn a_failed_archive_leaves_the_review_packets_and_counts_as_a_failure() {
        let fixture = Fixture::new();
        fixture.start();
        let dir = fixture.packets();
        fixture.finish();
        // A file where the archive folder belongs, so the copy cannot start.
        let blocker = fixture.home.join(".shprd").join("archive");
        if let Err(err) = std::fs::write(&blocker, "not a folder") {
            panic!("write {}: {err}", blocker.display());
        }

        let args = JanitorArgs {
            apply: true,
            archive_days: None,
            closed_runs: false,
            history: false,
        };
        assert!(
            plan_verb(&fixture.ctx, &args, Some(&fixture.home)).is_err(),
            "the step is reported as a failure"
        );
        assert!(
            dir.join("T1-a1/findings.json").is_file(),
            "a failed archive must not lose the folder"
        );
    }

    #[test]
    fn a_run_that_is_still_working_keeps_its_review_packets() {
        let fixture = Fixture::new();
        fixture.start();
        let dir = fixture.packets();

        fixture.apply();
        assert!(
            dir.join("T1-a1/findings.json").is_file(),
            "the folder stays"
        );
        assert!(!fixture.archived().exists(), "nothing may be archived yet");
        assert!(
            fixture.resource_events().is_empty(),
            "an unfinished run's packets are never recorded or removed"
        );
    }
}
