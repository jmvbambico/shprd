//! `shprd agent integrate`: landing a passed task's commits on the run's
//! integration branch.
//!
//! The git side of the work lives in [`shprd_git::integrate`]; this module
//! checks the ledger, finds what the task promises, and records the outcome.

use std::path::Path;

use anyhow::anyhow;
use shprd_core::event::{EventKind, Finding, Severity};
use shprd_core::state::Task;
use shprd_git::git::Git;
use shprd_git::integrate::{self, IntegrateError, TaskCommits};
use shprd_git::worktree::Layout;
use shprd_mux::Host;

use crate::cli::IntegrateArgs;
use crate::cmd::{emit, spawn};
use crate::ctx::{CliError, Ctx, resolve_home};

/// How many characters of a sha the human line shows.
const SHORT_SHA: usize = 7;

/// Lands a passed task's commits, or records a landing a caller did by hand.
///
/// The task has to be `Passed` with no unanswered failed gate, which is what
/// the `Integrated` rule checks, so a refused task touches no git state.
pub fn verb(
    mux: &dyn Host,
    ctx: &Ctx,
    args: &IntegrateArgs,
    home: Option<&Path>,
) -> Result<(), CliError> {
    if args.record_only {
        return record_only(mux, ctx, args, home);
    }
    let landed = EventKind::Integrated {
        task: args.task.clone(),
        commits: Vec::new(),
    };
    ctx.check(&landed)?;
    let home = resolve_home(home)?;
    let layout = Layout::from_settings(&home, &ctx.root);
    let repo_name = repo_name(ctx)?;
    // The run id only picks the lock, so it is the one thing read before it.
    let run_id = ctx
        .state()?
        .run
        .as_ref()
        .map(|run| run.run_id.clone())
        .ok_or_else(|| CliError::other(anyhow!("no run has started")))?;
    // The log is read *under* the lock and never before it: a landing that
    // finished between the read and the picks would have its commits picked
    // again on a re-run, and the crash the finding names is exactly a pick that
    // happened but whose event was never recorded.
    let _lock = crate::cmd::run_lock::lock_run_in(&home, &ctx.root, &repo_name, &run_id)?;
    let state = ctx.state()?;
    let run = state
        .run
        .as_ref()
        .ok_or_else(|| CliError::other(anyhow!("no run has started")))?;
    let task = state
        .tasks
        .get(&args.task)
        .cloned()
        .ok_or_else(|| CliError::other(anyhow!("unknown task {:?}", args.task)))?;
    if task.status == shprd_core::state::TaskStatus::Integrated {
        // A re-run after a pick whose event was never recorded: the task is in,
        // and picking it again would duplicate the commits.
        println!("{} is already integrated", args.task);
        return Ok(());
    }
    let branch = latest_branch(&task)?;
    let worktree = integrate::open_run_integration(
        &ctx.root,
        &layout,
        &repo_name,
        &run.run_id,
        &run.integration_branch,
        &run.base_branch,
    )
    .map_err(|err| CliError::other(anyhow!(err).context("opening the integration worktree")))?;
    let base_sha = merge_base(&ctx.root, &branch, &worktree.branch)?;
    let claimed = rev_list(&ctx.root, &base_sha, &branch)?;
    let commits = TaskCommits {
        branch,
        base_sha,
        claimed,
        scope: task.scope.clone(),
    };
    let picked = match integrate::integrate(&worktree, &commits) {
        Ok(picked) => picked,
        Err(IntegrateError::Conflict { commit, files }) => {
            return send_back(ctx, args, &task, &commit, &files);
        }
        Err(err) => return Err(failed(err)),
    };
    let event = ctx.commit(EventKind::Integrated {
        task: args.task.clone(),
        commits: picked.picked.clone(),
    })?;
    close_worker_tab(mux, ctx, Some(&home), &args.task);
    emit(ctx, &event)?;
    println!(
        "integrated {}: {} commit(s), head {}",
        args.task,
        picked.picked.len(),
        short(&picked.new_head)
    );
    Ok(())
}

/// Records that a task's commits landed, without touching a repository.
///
/// This is the M1 path: the caller did the merge and only needs the ledger to
/// know about it, so no commit list is invented here.
fn record_only(
    mux: &dyn Host,
    ctx: &Ctx,
    args: &IntegrateArgs,
    home: Option<&Path>,
) -> Result<(), CliError> {
    let event = ctx.commit(EventKind::Integrated {
        task: args.task.clone(),
        commits: Vec::new(),
    })?;
    close_worker_tab(mux, ctx, home, &args.task);
    emit(ctx, &event)
}

/// Closes the space an integrated task can no longer come back to.
///
/// Integration is the one event after which no attempt of the task can run in
/// its space again: a failed review sends a task back only while it is not yet
/// integrated. That is why the space outlives `reported` and ends here, and why
/// it is the whole space rather than the worker's tab — its reviewer is a tab of
/// it too, and neither can be used now. A close the host refuses is warned
/// about, never fatal — the landing is recorded, and run end sweeps whatever a
/// refusal leaves behind.
fn close_worker_tab(mux: &dyn Host, ctx: &Ctx, home: Option<&Path>, task: &str) {
    let Ok(home) = resolve_home(home) else {
        return;
    };
    let Ok(state) = ctx.state() else {
        return;
    };
    let Some(run) = state.run.as_ref().map(|run| run.run_id.clone()) else {
        return;
    };
    let layout = shprd_git::worktree::Layout::from_settings(&home, &ctx.root);
    let briefs = layout.briefs_dir();
    if let Err(err) = spawn::stop_task_agents(mux, &briefs, &run, task) {
        eprintln!("warning: {err}");
    }
}

/// The branch the task's latest attempt committed on.
fn latest_branch(task: &Task) -> Result<String, CliError> {
    match task.attempts.last() {
        Some(attempt) if !attempt.branch.trim().is_empty() => Ok(attempt.branch.clone()),
        Some(_) => Err(CliError::other(anyhow!(
            "task {:?} has no branch to integrate",
            task.id
        ))),
        None => Err(CliError::other(anyhow!(
            "task {:?} was never attempted",
            task.id
        ))),
    }
}

/// The name of the repository directory, which keeps repos apart on disk.
fn repo_name(ctx: &Ctx) -> Result<String, CliError> {
    ctx.root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| {
            CliError::other(anyhow!(
                "cannot name the repository: {} has no last path component",
                ctx.root.display()
            ))
        })
}

/// The commit both branches share, which is where the picks start.
fn merge_base(repo: &Path, branch: &str, integration: &str) -> Result<String, CliError> {
    let git = Git::new(repo);
    let base = git
        .run(&["merge-base", branch, integration])
        .map_err(|err| CliError::other(anyhow!(err).context("finding the merge base")))?;
    let base = base.trim().to_string();
    if base.is_empty() {
        return Err(CliError::other(anyhow!(
            "{branch:?} and {integration:?} share no commit"
        )));
    }
    Ok(base)
}

/// The commits on `branch` after `base`, oldest first.
fn rev_list(repo: &Path, base: &str, branch: &str) -> Result<Vec<String>, CliError> {
    let range = format!("{base}..{branch}");
    let raw = Git::new(repo)
        .run(&["rev-list", "--reverse", &range])
        .map_err(|err| CliError::other(anyhow!(err).context("listing the task's commits")))?;
    Ok(raw
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect())
}

/// Turns a failed integration into a process failure with its cause.
fn failed(err: IntegrateError) -> CliError {
    CliError::other(anyhow!(err).context("integrating the task"))
}

/// The short form of a sha, for the human line.
fn short(sha: &str) -> &str {
    sha.get(..SHORT_SHA).unwrap_or(sha)
}

/// Records a conflicting pick as a failed `integrate` gate and fails with
/// exit 2, so the task goes back to `Failed` and can be spawned again.
fn send_back(
    ctx: &Ctx,
    args: &IntegrateArgs,
    task: &Task,
    commit: &str,
    files: &[String],
) -> Result<(), CliError> {
    let attempt = task.attempts.last().map(|attempt| attempt.n).unwrap_or(1);
    let finding = Finding {
        severity: Severity::Major,
        title: "conflicts with the integration branch".to_string(),
        location: files.first().cloned(),
        detail: format!("cherry-pick of {commit} conflicts in {}", files.join(", ")),
    };
    let event = ctx.commit(EventKind::GateFailed {
        task: args.task.clone(),
        attempt,
        gate: "integrate".to_string(),
        findings: vec![finding],
        source: None,
    })?;
    emit(ctx, &event)?;
    Err(CliError::Invalid(anyhow!(
        "integrate {}: {} conflict(s) with the integration branch, task marked failed",
        args.task,
        files.len()
    )))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::PathBuf;
    use std::process::Command;

    use shprd_core::event::{Actor, ReportStatus, ReviewSource};
    use shprd_core::gate::REVIEW_GATE;
    use shprd_mux::TabId;
    use shprd_mux::fake::{Call, FakeMux};
    use tempfile::TempDir;

    use super::*;

    /// Runs one git command in `dir`, panicking on failure.
    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap_or_else(|err| panic!("git {args:?}: {err}"));
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A repository with `main`, a task branch one commit ahead, and a home.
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
            git(root, &["config", "user.name", "shprd tests"]);
            git(root, &["config", "user.email", "tests@example.invalid"]);
            git(root, &["config", "commit.gpgsign", "false"]);
            std::fs::write(root.join("README.md"), "scratch\n").unwrap();
            git(root, &["add", "."]);
            git(root, &["commit", "-q", "-m", "first"]);
            git(root, &["checkout", "-q", "-b", "feature/t1"]);
            std::fs::write(root.join("README.md"), "scratch\nand the work\n").unwrap();
            git(root, &["commit", "-q", "-a", "-m", "t1 work"]);
            git(root, &["checkout", "-q", "main"]);
            Scratch { repo, home }
        }

        fn root(&self) -> &Path {
            self.repo.path()
        }

        fn repo_name(&self) -> String {
            self.root()
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        }

        /// The briefs directory the run records its tabs under, keyed on the
        /// repository as the verb's own lookup is.
        fn briefs(&self) -> PathBuf {
            shprd_git::worktree::Layout::from_settings(self.home.path(), self.root()).briefs_dir()
        }

        /// A run with `T1` spawned on the task branch, unreported.
        fn ctx(&self) -> Ctx {
            let ctx = Ctx::new(self.root().to_path_buf(), Actor::Human, false, true);
            ctx.commit(EventKind::RunStarted {
                run_id: "t1".to_string(),
                repo: self.root().display().to_string(),
                base_branch: "main".to_string(),
                integration_branch: "shprd/t1/int".to_string(),
            })
            .unwrap_or_else(|err| panic!("{err}"));
            ctx.commit(EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "Land the work".to_string(),
                scope: vec!["README.md".to_string()],
                acceptance: vec!["it lands".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            })
            .unwrap_or_else(|err| panic!("{err}"));
            ctx.commit(EventKind::Spawned {
                task: "T1".to_string(),
                attempt: 1,
                agent: "sh".to_string(),
                model: None,
                worktree: "/tmp/wt/T1".to_string(),
                branch: "feature/t1".to_string(),
            })
            .unwrap_or_else(|err| panic!("{err}"));
            ctx
        }

        /// Records the attempt's report, the step that must not close the tab.
        fn reported(&self, ctx: &Ctx) {
            ctx.commit(EventKind::Reported {
                task: "T1".to_string(),
                attempt: 1,
                status: ReportStatus::Completed,
                summary: "did the work".to_string(),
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

        /// Records the review pass that makes the task integrable.
        fn passed(&self, ctx: &Ctx) {
            self.reported(ctx);
            // A verdict answers a request, so the log records the dispatch
            // first, exactly as `shprd agent review` does.
            ctx.commit(EventKind::ReviewRequested {
                task: "T1".to_string(),
                attempt: 1,
                reviewer: "codex/m1".to_string(),
                degraded: false,
                note: None,
                head: None,
            })
            .unwrap_or_else(|err| panic!("{err}"));
            let request_seq = ctx
                .state()
                .unwrap_or_else(|err| panic!("{err}"))
                .tasks
                .get("T1")
                .and_then(|task| task.attempts.last())
                .and_then(|attempt| attempt.reviews.last())
                .map(|request| request.seq)
                .unwrap_or_else(|| panic!("no review request was recorded"));
            // Only the engine records a review verdict, and it carries the
            // reviewer's provenance, exactly as the verdict verb records it.
            ctx.as_actor(Actor::Engine)
                .commit(EventKind::GatePassed {
                    task: "T1".to_string(),
                    attempt: 1,
                    gate: REVIEW_GATE.to_string(),
                    findings: Vec::new(),
                    source: Some(ReviewSource {
                        reviewer: "codex/m1".to_string(),
                        findings_sha256: "ba7816bf".to_string(),
                        request_seq,
                    }),
                })
                .unwrap_or_else(|err| panic!("{err}"));
        }

        /// A host with the repository's one space, the worker the attempt
        /// recorded beside its brief (headless: no tab, no space of its own),
        /// and a second task's worker beside it.
        ///
        /// The second worker is what a landing must not touch: a close that
        /// reached another task's agent would take work the run still wants.
        fn mux_with_worker(&self) -> (FakeMux, String) {
            let mux = FakeMux::default();
            let space = mux
                .create_space(&spawn::repo_space_name(&self.repo_name()), self.root())
                .unwrap_or_else(|err| panic!("{err}"));
            let start = |task: &str| {
                mux.spawn_agent(&shprd_mux::AgentLaunch {
                    space: &space.id,
                    title: "worker",
                    argv: &[],
                    env: &[],
                    cwd: self.root(),
                    role: shprd_mux::AgentRole::Worker,
                    task: Some(task),
                    program: "claude",
                    parent: None,
                })
                .unwrap_or_else(|err| panic!("{err}"))
            };
            let tab = start("T1");
            start("T2");
            let record = spawn::tab_path(&self.briefs(), "t1", "T1", 1);
            std::fs::create_dir_all(self.briefs().join("t1")).unwrap_or_else(|err| panic!("{err}"));
            std::fs::write(record, tab.id.as_str()).unwrap_or_else(|err| panic!("{err}"));
            (mux, tab.id.to_string())
        }

        /// Whether `tab` is still open on `mux`: a tab of a space or a headless
        /// agent's handle.
        fn still_open(&self, mux: &FakeMux, tab: &str) -> bool {
            let _ = self;
            spawn::all_handles(mux)
                .unwrap_or_default()
                .iter()
                .any(|open| open.id == TabId::new(tab))
        }

        /// The spaces the host still has, by label.
        fn spaces(&self, mux: &FakeMux) -> Vec<String> {
            mux.list_spaces()
                .unwrap_or_else(|err| panic!("{err}"))
                .into_iter()
                .map(|space| space.name)
                .collect()
        }
    }

    /// The one-shot args a test integrates `T1` with.
    fn args() -> IntegrateArgs {
        IntegrateArgs {
            task: "T1".to_string(),
            record_only: false,
        }
    }

    #[test]
    fn a_reported_task_keeps_its_worker_tab() {
        // A failed review sends the task back to the same worker, so the report
        // cannot end its tab: only integration takes that possibility away.
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.reported(&ctx);
        let (mux, tab) = scratch.mux_with_worker();

        assert!(
            scratch.still_open(&mux, &tab),
            "a reported task's worker tab must stay open"
        );
    }

    #[test]
    fn integrating_a_task_closes_its_worker_tab() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.passed(&ctx);
        let (mux, tab) = scratch.mux_with_worker();
        assert!(
            scratch.still_open(&mux, &tab),
            "the attempt left no worker tab to close"
        );

        verb(&mux, &ctx, &args(), Some(scratch.home.path())).unwrap_or_else(|err| panic!("{err}"));

        assert_eq!(
            ctx.state().unwrap_or_else(|err| panic!("{err}")).tasks["T1"].status,
            shprd_core::state::TaskStatus::Integrated,
            "the landing was not recorded"
        );
        assert!(
            !scratch.still_open(&mux, &tab),
            "the worker tab {tab} outlived the task's integration"
        );
    }

    /// A landing stops the task's own agent, and nothing else.
    ///
    /// Workers have no space or tab of their own, so what a landing may touch is
    /// the handle the attempt recorded: the neighbour's worker keeps running and
    /// the repository's space stays.
    #[test]
    fn a_landing_stops_the_tasks_agent_and_no_other() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.passed(&ctx);
        let (mux, tab) = scratch.mux_with_worker();
        let repo = spawn::repo_space_name(&scratch.repo_name());
        assert_eq!(scratch.spaces(&mux), vec![repo.clone()]);
        assert_eq!(mux.list_agents().unwrap_or_default().len(), 2);

        verb(&mux, &ctx, &args(), Some(scratch.home.path())).unwrap_or_else(|err| panic!("{err}"));

        assert!(!scratch.still_open(&mux, &tab), "T1's agent was stopped");
        let left = mux.list_agents().unwrap_or_default();
        assert_eq!(left.len(), 1, "only the landed task's agent is gone");
        assert_eq!(left[0].task.as_deref(), Some("T2"));
        assert_eq!(scratch.spaces(&mux), vec![repo], "the space stays");
        assert!(
            !mux.calls()
                .iter()
                .any(|call| matches!(call, Call::CloseSpace(_))),
            "no space is ever closed for a task: {:?}",
            mux.calls()
        );
    }

    #[test]
    fn a_vanished_worker_tab_does_not_fail_the_integration() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        scratch.passed(&ctx);
        let (mux, tab) = scratch.mux_with_worker();
        // A human closed the tab first: that is the state integration wants.
        mux.close_tab(&TabId::new(&tab))
            .unwrap_or_else(|err| panic!("{err}"));

        verb(&mux, &ctx, &args(), Some(scratch.home.path())).unwrap_or_else(|err| panic!("{err}"));
    }
}
