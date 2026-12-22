//! `shprd gate`: run the integration branch's gates once, in its worktree.
//!
//! The commands come from `[gates] integration` in the config, because they are
//! the repository's own definition of "green". They run in the integration
//! worktree, never in the user's checkout, with the clean worker environment,
//! and the whole verdict is appended to the log as one
//! [`EventKind::FullGate`] event: a pass or a fail is a fact a later reader can
//! check without the machine that produced it.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::anyhow;
use shprd_agents::env::{EnvContext, Role, launch_env};
use shprd_core::config::{self, Config};
use shprd_core::event::{EventKind, GateStep};
use shprd_git::gate::{self, GateRun};
use shprd_git::git::Git;
use shprd_git::integrate;

use crate::cli::FullGateArgs;
use crate::cmd::run_lock;
use crate::ctx::{CliError, Ctx, resolve_home, resolve_layout};

/// The final step recorded when the gate itself changed the worktree.
const WORKTREE_CHANGED: &str = "worktree changed by the gate";

/// The message printed when the config defines no integration gate.
const NO_GATE: &str =
    "no integration gate configured: set [gates] integration in .shprd/config.toml";

/// Runs the integration gate and records what happened.
///
/// Exits 2 when there is nothing to run or the worktree is not clean, 1 when a
/// step fails, and 0 only when every step passed. The event is appended in
/// every case the commands ran: a failed gate is still a result.
pub fn gate_verb(ctx: &Ctx, args: &FullGateArgs, home: Option<&Path>) -> Result<(), CliError> {
    let state = ctx.state()?;
    let run = state
        .run
        .as_ref()
        .ok_or_else(|| CliError::other(anyhow!("no run yet: start one with `shprd run start`")))?;
    if state.finished {
        return Err(CliError::other(anyhow!(
            "the run has finished: there is no gate to run"
        )));
    }
    let config = load_config(ctx, home)?;
    let commands = &config.gates.integration;
    if commands.is_empty() {
        return Err(CliError::Invalid(anyhow!(NO_GATE)));
    }
    let home = resolve_home(home)?;
    let layout = resolve_layout(Some(&home), &ctx.root)?;
    let repo_name = ctx
        .root
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .ok_or_else(|| CliError::other(anyhow!("{} has no directory name", ctx.root.display())))?;
    // Held for the whole gate: a merge or a cherry-pick in flight would change
    // the tree under the commands, and the head the verdict is pinned to.
    let _lock = run_lock::lock_run_in(&home, &ctx.root, &repo_name, &run.run_id)?;
    let worktree = integrate::open_run_integration(
        &ctx.root,
        &layout,
        &repo_name,
        &run.run_id,
        &run.integration_branch,
        &run.base_branch,
    )
    .map_err(|err| CliError::other(anyhow!(err).context("opening the integration worktree")))?;
    let git = Git::new(&worktree.path);
    let clean = git
        .is_clean()
        .map_err(|err| CliError::other(anyhow!(err).context("reading the integration worktree")))?;
    if !clean {
        return Err(CliError::Invalid(anyhow!(
            "the integration worktree at {} has uncommitted changes",
            worktree.path.display()
        )));
    }

    let head = git
        .head_sha()
        .map_err(|err| CliError::other(anyhow!(err).context("reading the integration head")))?;
    let env = worker_env(&worktree.path, &run.run_id, Some(&home));
    let timeout = Duration::from_secs(args.timeout_secs);
    let ran = gate::run_gate(&worktree.path, commands, timeout, &env);
    // A gate runs commands, never edits: a step that leaves the worktree dirty
    // or moves its HEAD changed the thing it was asked to judge, so the verdict
    // is a failure whatever the exit codes said.
    let changed = worktree_changed(&git, &head)?;
    let outcome = if changed {
        let mut steps = ran.steps.clone();
        steps.push(GateStep {
            command: WORKTREE_CHANGED.to_string(),
            exit_code: Some(1),
            duration_ms: 0,
            output_tail: WORKTREE_CHANGED.to_string(),
        });
        GateRun {
            passed: false,
            steps,
        }
    } else {
        ran
    };
    if !ctx.json {
        print_steps(&outcome);
    }
    let event = ctx.commit(EventKind::FullGate {
        head,
        passed: outcome.passed,
        steps: outcome.steps.clone(),
    })?;
    super::emit(ctx, &event)?;
    if outcome.passed {
        return Ok(());
    }
    if changed {
        return Err(CliError::other(anyhow!(
            "the integration gate changed its own worktree: leave the tree clean and its head \
             where the gate found it, then run `shprd gate` again"
        )));
    }
    Err(CliError::other(anyhow!(
        "the integration gate failed: fix it on the integration branch and run `shprd gate` again"
    )))
}

/// True when the gate left the worktree dirty or moved its HEAD from `head`.
fn worktree_changed(git: &Git, head: &str) -> Result<bool, CliError> {
    let clean = git.is_clean().map_err(|err| {
        CliError::other(anyhow!(err).context("re-reading the integration worktree"))
    })?;
    let after = git
        .head_sha()
        .map_err(|err| CliError::other(anyhow!(err).context("re-reading the integration head")))?;
    Ok(!clean || after != head)
}

/// The config's `[gates]`, with the repo file winning over the global one.
fn load_config(ctx: &Ctx, home: Option<&Path>) -> Result<Config, CliError> {
    let home = resolve_home(home)?;
    let global = home.join(".config").join("shprd").join("config.toml");
    let repo = ctx.root.join(".shprd").join("config.toml");
    config::load(Some(&global), Some(&repo))
        .map_err(|err| CliError::other(anyhow!(err).context("loading the config")))
}

/// The clean environment a gate's commands get, as `Command` env pairs.
///
/// A gate is a worker's command in every sense that matters: it must not see a
/// remote credential, and it must not wait on a git prompt.
///
/// The actor is `engine`, not `worker`: `worker` is no actor the CLI knows, so a
/// nested `shprd` run inside a gate step would die on `unknown actor`. Gating is
/// the engine's own work — spawning, gating, integrating — so `engine` names who
/// is really acting; `agent:<ID>` would claim a specific agent ran the gate and
/// the orchestrator did not.
fn worker_env(worktree: &Path, run_id: &str, home: Option<&Path>) -> Vec<(String, Option<String>)> {
    let base: BTreeMap<String, String> = std::env::vars().collect();
    let ctx = EnvContext {
        actor: "engine".to_string(),
        task: None,
        run: Some(run_id.to_string()),
        repo: worktree.to_path_buf(),
        // A gate step often runs `shprd` itself, and must resolve the config and
        // harness table this engine did.
        home: match home {
            Some(h) => Some(h.to_path_buf()),
            None => crate::ctx::resolve_home(None).ok(),
        },
        bin: shprd_agents::env::service_bin(),
        data: crate::cmd::roster::resolve_data_dir()
            .env_value()
            .map(Path::to_path_buf),
    };
    launch_env(&base, Role::Worker, &ctx).as_pairs()
}

/// Prints one line per step: a mark, the command, and how long it took.
fn print_steps(outcome: &GateRun) {
    for step in &outcome.steps {
        let mark = if step.exit_code == Some(0) {
            "✓"
        } else {
            "✗"
        };
        println!("{mark} {} ({}s)", step.command, step.duration_ms / 1000);
    }
}

#[cfg(test)]
mod tests {
    use shprd_core::event::Actor;

    use super::*;
    use crate::ctx::parse_actor;

    /// The gate hands its commands a `SHPRD_ACTOR` the CLI itself accepts, so a
    /// nested `shprd` run inside a gate step does not fail on an unknown actor.
    #[test]
    fn worker_env_sets_an_actor_the_cli_parses() {
        let pairs = worker_env(Path::new("/repo"), "run-1", None);
        let raw = pairs
            .iter()
            .find(|(name, _)| name == "SHPRD_ACTOR")
            .and_then(|(_, value)| value.as_deref())
            .unwrap_or_else(|| panic!("worker_env sets no SHPRD_ACTOR: {pairs:?}"));
        let parsed = parse_actor(raw)
            .unwrap_or_else(|err| panic!("worker_env sets SHPRD_ACTOR={raw:?}: {err}"));
        assert_eq!(parsed, Actor::Engine);
    }
}
