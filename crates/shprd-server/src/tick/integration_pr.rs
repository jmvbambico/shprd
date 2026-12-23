//! The run's one pull request into the release branch, opened by the engine.
//!
//! With `tasks.merge = auto` every task lands on the run's integration branch
//! by itself, so the person accepts no individual task. Once every task has
//! landed or been dropped, this pass runs the repository's full checks on the
//! integration branch and, when they pass, opens one pull request from it into
//! the release target. That pull request is the only thing left for the person.
//! When the checks fail the person is told nothing: the coordinator gets the
//! failing command and its output, to file a fix task.
//!
//! What was done is read from the log, never from the forge alone, so the pass
//! is safe to repeat: a recorded full gate at the current head is not run again,
//! and a recorded pull request ends the pass for good (a merged one is not
//! found open on the forge, and must not be opened a second time).

use std::time::Duration;

use shprd_core::event::{EventKind, GateStep};
use shprd_core::state::RunState;
use shprd_git::gate::{self, GateRun};
use shprd_git::git::Git;
use shprd_git::integrate;
use shprd_git::worktree::Layout;

use super::Worker;

/// How long one full-gate command may run before it is killed.
const STEP_TIMEOUT: Duration = Duration::from_secs(1800);

/// The step recorded when a gate left the worktree changed.
const WORKTREE_CHANGED: &str = "worktree changed by the gate";

/// How many trailing lines of a failed step the coordinator is shown.
const TAIL_LINES: usize = 20;

/// The most characters of a failed step's output the coordinator is shown.
const TAIL_CHARS: usize = 1500;

impl Worker {
    /// Runs the full checks on the integration branch and opens the run's pull
    /// request, once every task has landed or been dropped.
    ///
    /// Does nothing unless `tasks.merge` is `auto`, the repository has a forge,
    /// the release target is a different branch from the integration branch, and
    /// the run has no pull request recorded yet.
    pub(super) fn integration_pass(&self, state: &RunState, config: &shprd_core::config::Config) {
        if self.local
            || config.land.merge != shprd_core::config::MergePolicy::Auto
            || state.pr.is_some()
            || state.finished
            || crate::snapshot::integration_pr(state).is_none()
        {
            return;
        }
        let Some(run) = state.run.as_ref() else {
            return;
        };
        let release = crate::release::settings(Some(&self.home), &self.repo);
        let target = if release.target.is_empty() {
            run.base_branch.clone()
        } else {
            release.target.clone()
        };
        if target == run.integration_branch {
            return;
        }
        // A full gate builds in the integration worktree: it waits for space the
        // way a start does, and runs again once it is back.
        if self.disk_held().is_some() {
            return;
        }
        let Some(repo_name) = self
            .repo
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            return;
        };
        let layout = Layout::from_settings(&self.home, &self.repo);
        // A landing, a sync or a hand-run gate holds the lock: leave it be and
        // look again on the next pass.
        let Ok(Some(_lock)) = integrate::try_lock_run_in(&layout, &repo_name, &run.run_id) else {
            return;
        };
        let worktree = match integrate::open_integration_branch(
            &self.repo,
            &layout,
            &repo_name,
            &run.run_id,
            &run.integration_branch,
            &target,
        ) {
            Ok(worktree) => worktree,
            Err(err) => {
                tracing::warn!(%err, "could not open the integration worktree for the full gate");
                return;
            }
        };
        self.gate_and_open(state, config, &worktree, &target);
        if let Err(err) = integrate::release_integration(&worktree) {
            tracing::warn!(%err, "could not detach the integration worktree");
        }
    }

    /// The gate and the pull request, with the integration worktree open.
    fn gate_and_open(
        &self,
        state: &RunState,
        config: &shprd_core::config::Config,
        worktree: &integrate::IntegrationWorktree,
        target: &str,
    ) {
        let git = Git::new(&worktree.path);
        let Ok(head) = git.head_sha() else {
            return;
        };
        let commands = &config.gates.integration;
        let run_id = state.run.as_ref().map_or("", |run| run.run_id.as_str());
        if !commands.is_empty() {
            match &state.last_full_gate {
                // This head's verdict is already in the log: a failure was told
                // once, a pass is not run again.
                Some((gated, false, _)) if *gated == head => {
                    self.tell_gate_failure(state, &head, None);
                    return;
                }
                Some((gated, true, _)) if *gated == head => {}
                _ => {
                    let outcome = self.run_full_gate(&git, worktree, commands, &head, run_id);
                    let passed = outcome.passed;
                    let failed = outcome.steps.last().cloned();
                    let recorded = self.commit(EventKind::FullGate {
                        head: head.clone(),
                        passed,
                        steps: outcome.steps,
                    });
                    match recorded {
                        Ok(seq) => self.notify(Some(seq)),
                        Err(err) => {
                            tracing::warn!(%err, "could not record the full gate");
                            return;
                        }
                    }
                    if !passed {
                        self.tell_gate_failure(state, &head, failed.as_ref());
                        return;
                    }
                }
            }
        }
        self.open_pull_request(state, worktree, target);
    }

    /// Runs the gate commands in the integration worktree. A step that leaves
    /// the worktree dirty or moves its head changed what it was asked to judge,
    /// so the run fails whatever the exit codes said; the tree is put back.
    fn run_full_gate(
        &self,
        git: &Git,
        worktree: &integrate::IntegrationWorktree,
        commands: &[String],
        head: &str,
        run_id: &str,
    ) -> GateRun {
        let env = self.gate_env(&worktree.path, run_id);
        let mut run = gate::run_gate(&worktree.path, commands, STEP_TIMEOUT, &env);
        let clean = git.is_clean().unwrap_or(false);
        let moved = git.head_sha().map_or(true, |after| after != head);
        if !clean || moved {
            let _ = git.run(&["reset", "--hard", head]);
            let _ = git.run(&["clean", "-fd"]);
            run.passed = false;
            run.steps.push(GateStep {
                command: WORKTREE_CHANGED.to_string(),
                exit_code: Some(1),
                duration_ms: 0,
                output_tail: WORKTREE_CHANGED.to_string(),
            });
        }
        run
    }

    /// The clean environment a gate's commands get: no remote credential, and
    /// the engine as the actor, as `shprd gate` gives it.
    fn gate_env(&self, worktree: &std::path::Path, run: &str) -> Vec<(String, Option<String>)> {
        use shprd_agents::env::{EnvContext, Role, launch_env};
        let base: std::collections::BTreeMap<String, String> = std::env::vars().collect();
        let ctx = EnvContext {
            actor: "engine".to_string(),
            task: None,
            run: Some(run.to_string()),
            repo: worktree.to_path_buf(),
            home: Some(self.home.clone()),
            bin: shprd_agents::env::service_bin(),
            data: None,
        };
        let mut pairs = launch_env(&base, Role::Worker, &ctx).as_pairs();
        pairs.extend(self.build_cache_env(run, worktree, "_int"));
        pairs
    }

    /// Pushes the integration branch and opens the pull request into `target`,
    /// or refreshes the body of one a crashed pass left open.
    fn open_pull_request(
        &self,
        state: &RunState,
        worktree: &integrate::IntegrationWorktree,
        target: &str,
    ) {
        let Some(run) = state.run.as_ref() else {
            return;
        };
        let events = match crate::ledger::read_since(&self.repo, 0) {
            Ok(events) => events,
            Err(err) => {
                tracing::warn!(%err, "could not read the log for the pull request body");
                return;
            }
        };
        let protected = shprd_git::changed::protected_for_run(&self.repo, Some(&self.home), state);
        let body = shprd_views::pr::run_pr_body(state, &events, &protected);
        let body_file = worktree
            .path
            .parent()
            .unwrap_or(&worktree.path)
            .join("pr-body.md");
        if let Err(err) = std::fs::write(&body_file, body) {
            tracing::warn!(%err, "could not write the pull request body");
            return;
        }
        let git = Git::new(&worktree.path).with_settings_push_timeout(&self.home, &self.repo);
        if let Err(err) = git.push_branch(&["-u"], "origin", &worktree.branch, &worktree.branch) {
            tracing::warn!(%err, "could not push the integration branch");
            return;
        }
        let title = format!("{}: {}", run.run_id, first_title(state));
        let forge = self.forge();
        let pr = match forge.find_open(&worktree.branch) {
            Ok(Some(open)) => {
                if let Err(err) = forge.edit_body(open.number, &body_file) {
                    tracing::warn!(%err, "could not refresh the pull request body");
                }
                open
            }
            Ok(None) => match forge.create(target, &worktree.branch, &title, &body_file) {
                Ok(created) => created,
                Err(err) => {
                    tracing::warn!(%err, "could not open the pull request");
                    return;
                }
            },
            Err(err) => {
                tracing::warn!(%err, "could not ask the forge for the pull request");
                return;
            }
        };
        match self.commit(EventKind::PrOpened {
            number: pr.number,
            url: pr.url,
            head: worktree.branch.clone(),
        }) {
            Ok(seq) => self.notify(Some(seq)),
            Err(err) => tracing::warn!(%err, "could not record the pull request"),
        }
    }

    /// Tells the coordinator, once per head, that the full checks failed: the
    /// failing command, its exit code and the tail of its output. No card and no
    /// escalation: a fix task is the coordinator's to file.
    fn tell_gate_failure(&self, state: &RunState, head: &str, step: Option<&GateStep>) {
        let memory = self.state_dir.join("integration-news");
        let key = format!("gate:{head}");
        if std::fs::read_to_string(&memory).is_ok_and(|told| told == key) {
            return;
        }
        let Some(desk) = &self.news else {
            return;
        };
        let Some(pane) = desk.coordinator.pane(state) else {
            return;
        };
        let detail = match step {
            Some(step) => format!(
                "`{}` {} on {}:\n{}",
                step.command,
                match step.exit_code {
                    Some(code) => format!("exited {code}"),
                    None => "timed out".to_string(),
                },
                short(head),
                tail_of(&step.output_tail)
            ),
            None => format!(
                "the last full gate failed on {}: run `shprd gate` for its steps",
                short(head)
            ),
        };
        let line = shprd_views::news::run_wide_line(
            &format!(
                "the full checks failed on the integration branch; no pull request is opened. {detail}"
            ),
            "file a fix task; the pull request opens by itself once the checks pass",
        );
        if desk.coordinator.tell(&pane, &line).is_ok() {
            let _ = std::fs::create_dir_all(&self.state_dir);
            let _ = std::fs::write(&memory, key);
        }
    }
}

/// The first landed task's title, for the pull request's own.
fn first_title(state: &RunState) -> String {
    state
        .tasks
        .values()
        .find(|task| task.status == shprd_core::state::TaskStatus::Integrated)
        .map(|task| task.title.clone())
        .unwrap_or_default()
}

/// The first seven characters of a sha.
fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// The last lines of a step's output, bounded.
fn tail_of(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let from = lines.len().saturating_sub(TAIL_LINES);
    let text = lines[from..].join("\n");
    let skip = text.chars().count().saturating_sub(TAIL_CHARS);
    text.chars().skip(skip).collect()
}
