//! The sweep of what landed: closed runs' worktrees and branches, local and on
//! `origin`, and the engine's per-task remote cleanup. Real git, with a bare
//! `origin` inside the test's temp directory; nothing reaches a network.

mod support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use shprd_core::state::RunState;
use shprd_git::janitor::Action;
use shprd_git::sweep::{self, ClosedRun, StepKind};
use shprd_git::worktree::Layout;

use support::{Repo, git_in, integrated_run};

const REPO_NAME: &str = "repo";

fn bare_origin(repo: &Repo) -> PathBuf {
    let path = repo.path.parent().unwrap_or(&repo.path).join("origin.git");
    let text = path.display().to_string();
    git_in(&repo.path, &["init", "--bare", &text]);
    repo.git(&["remote", "add", "origin", &text]);
    repo.git(&["push", "origin", "main"]);
    path
}

fn remote_heads(origin: &Path) -> BTreeSet<String> {
    git_in(origin, &["for-each-ref", "--format=%(refname:short)"])
        .lines()
        .map(str::to_string)
        .collect()
}

fn local_heads(repo: &Repo) -> BTreeSet<String> {
    repo.git(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])
        .lines()
        .map(str::to_string)
        .collect()
}

/// A branch cut from main with one commit, pushed to origin.
fn pushed_branch(repo: &Repo, name: &str, file: &str) {
    repo.git(&["checkout", "-q", "-b", name, "main"]);
    repo.commit(file, "work\n", &format!("work on {name}"));
    repo.git(&["push", "-q", "origin", name]);
    repo.git(&["checkout", "-q", "main"]);
}

/// `integration/m1` holding `branches` merged in, pushed to origin.
fn integration_with(repo: &Repo, branches: &[&str]) {
    repo.git(&["checkout", "-q", "-b", "integration/m1", "main"]);
    for branch in branches {
        repo.git(&[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            &format!("land {branch}"),
            branch,
        ]);
    }
    repo.git(&["push", "-q", "origin", "integration/m1"]);
    repo.git(&["checkout", "-q", "main"]);
}

fn closed_run(recorded: &[&str]) -> ClosedRun {
    ClosedRun {
        run_id: "r1".to_string(),
        integration_branch: "integration/m1".to_string(),
        base_branch: "main".to_string(),
        recorded: recorded.iter().map(|name| (*name).to_string()).collect(),
        state: RunState::default(),
    }
}

/// A closed run with a landed task, an unmerged one, a dirty worktree, and
/// branches shprd never made.
struct Fixture {
    repo: Repo,
    origin: PathBuf,
    layout: Layout,
    dirty_tree: PathBuf,
}

fn fixture() -> Fixture {
    let repo = Repo::new();
    let origin = bare_origin(&repo);
    let layout = repo.layout();
    pushed_branch(&repo, "shprd/r1/T1", "t1.txt");
    pushed_branch(&repo, "shprd/r1/T2", "t2.txt");
    pushed_branch(&repo, "shprd/r1/T3", "t3.txt");
    pushed_branch(&repo, "work/recorded", "rec.txt");
    pushed_branch(&repo, "work/stranger", "str.txt");
    pushed_branch(&repo, "feature/mine", "mine.txt");
    integration_with(
        &repo,
        &[
            "shprd/r1/T1",
            "shprd/r1/T3",
            "work/recorded",
            "work/stranger",
            "feature/mine",
        ],
    );
    // T3 landed, but its worktree still holds an untracked file.
    let dirty_tree = layout.path(REPO_NAME, "r1", "T3");
    if let Some(parent) = dirty_tree.parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|err| panic!("mkdir: {err}"));
    }
    repo.git(&[
        "worktree",
        "add",
        &dirty_tree.display().to_string(),
        "shprd/r1/T3",
    ]);
    std::fs::write(dirty_tree.join("notes.txt"), "mine\n").unwrap_or_else(|err| panic!("{err}"));
    Fixture {
        repo,
        origin,
        layout,
        dirty_tree,
    }
}

fn plan(fx: &Fixture) -> Vec<sweep::Step> {
    let runs = [closed_run(&["work/recorded"])];
    sweep::plan_closed_runs(&fx.repo.path, &fx.layout, REPO_NAME, &runs, true)
}

fn find<'a>(steps: &'a [sweep::Step], kind: StepKind, name: &str) -> &'a sweep::Step {
    steps
        .iter()
        .find(|step| step.kind == kind && step.name == name)
        .unwrap_or_else(|| panic!("no {kind:?} step for {name}: {steps:#?}"))
}

#[test]
fn the_plan_lists_what_goes_and_what_stays_and_changes_nothing() {
    let fx = fixture();
    let local_before = local_heads(&fx.repo);
    let remote_before = remote_heads(&fx.origin);
    let steps = plan(&fx);

    assert!(find(&steps, StepKind::LocalBranch, "shprd/r1/T1").remove);
    assert!(find(&steps, StepKind::OriginBranch, "shprd/r1/T1").remove);
    // Never merged: kept, and the plan says so.
    let t2 = find(&steps, StepKind::LocalBranch, "shprd/r1/T2");
    assert!(!t2.remove, "{t2:?}");
    assert!(t2.reason.contains("not contained"), "{t2:?}");
    assert!(!find(&steps, StepKind::OriginBranch, "shprd/r1/T2").remove);
    // Landed, but its worktree has an untracked file.
    let tree = find(
        &steps,
        StepKind::Worktree,
        &fx.dirty_tree
            .canonicalize()
            .unwrap_or_default()
            .display()
            .to_string(),
    );
    assert!(
        !tree.remove && tree.reason.contains("uncommitted"),
        "{tree:?}"
    );
    assert!(!find(&steps, StepKind::LocalBranch, "shprd/r1/T3").remove);
    // Its origin copy is wholly landed, so that copy alone goes.
    assert!(find(&steps, StepKind::OriginBranch, "shprd/r1/T3").remove);
    // A branch the ledger recorded goes; one it did not is not even listed.
    assert!(find(&steps, StepKind::LocalBranch, "work/recorded").remove);
    for foreign in ["work/stranger", "feature/mine", "integration/m1", "main"] {
        assert!(
            steps.iter().all(|step| step.name != foreign),
            "{foreign} must not be planned: {steps:#?}"
        );
    }
    // A plan writes nothing.
    assert_eq!(local_heads(&fx.repo), local_before);
    assert_eq!(remote_heads(&fx.origin), remote_before);
}

#[test]
fn apply_removes_the_landed_and_keeps_everything_else() {
    let fx = fixture();
    let runs = [closed_run(&["work/recorded"])];
    let steps = sweep::plan_closed_runs(&fx.repo.path, &fx.layout, REPO_NAME, &runs, true);
    let outcomes = sweep::apply(&fx.repo.path, &fx.layout, &runs, &steps);
    for outcome in &outcomes {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    let local = local_heads(&fx.repo);
    let remote = remote_heads(&fx.origin);
    assert!(!local.contains("shprd/r1/T1"), "{local:?}");
    assert!(!remote.contains("shprd/r1/T1"), "{remote:?}");
    assert!(!local.contains("work/recorded") && !remote.contains("work/recorded"));
    // Kept: unmerged, dirty, foreign, protected.
    for kept in [
        "shprd/r1/T2",
        "work/stranger",
        "feature/mine",
        "integration/m1",
        "main",
    ] {
        assert!(local.contains(kept), "{kept} must stay locally: {local:?}");
        assert!(
            remote.contains(kept),
            "{kept} must stay on origin: {remote:?}"
        );
    }
    assert!(
        fx.dirty_tree.join("notes.txt").is_file(),
        "the dirty worktree stays"
    );
    // The archive ref the restore verb reads is left behind.
    let refs = fx
        .repo
        .git(&["for-each-ref", "--format=%(refname)", "refs/shprd/archive"]);
    assert!(refs.contains("r1"), "an archive ref must remain: {refs:?}");
}

#[test]
fn a_clean_worktree_of_a_landed_branch_goes_with_its_branch() {
    let fx = fixture();
    std::fs::remove_file(fx.dirty_tree.join("notes.txt")).unwrap_or_else(|err| panic!("{err}"));
    let runs = [closed_run(&[])];
    let steps = sweep::plan_closed_runs(&fx.repo.path, &fx.layout, REPO_NAME, &runs, true);
    for outcome in sweep::apply(&fx.repo.path, &fx.layout, &runs, &steps) {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    assert!(!fx.dirty_tree.exists(), "the worktree goes");
    assert!(!local_heads(&fx.repo).contains("shprd/r1/T3"));
    assert!(!remote_heads(&fx.origin).contains("shprd/r1/T3"));
}

#[test]
fn a_squash_merged_branch_counts_as_landed() {
    let repo = Repo::new();
    let origin = bare_origin(&repo);
    pushed_branch(&repo, "shprd/r1/S1", "s1.txt");
    repo.git(&["checkout", "-q", "-b", "integration/m1", "main"]);
    repo.git(&["merge", "-q", "--squash", "shprd/r1/S1"]);
    repo.git(&["commit", "-q", "-m", "squashed S1"]);
    repo.git(&["push", "-q", "origin", "integration/m1"]);
    repo.git(&["checkout", "-q", "main"]);
    let runs = [closed_run(&[])];
    let steps = sweep::plan_closed_runs(&repo.path, &repo.layout(), REPO_NAME, &runs, true);
    assert!(
        find(&steps, StepKind::OriginBranch, "shprd/r1/S1").remove,
        "{steps:#?}"
    );
    sweep::apply(&repo.path, &repo.layout(), &runs, &steps);
    assert!(!remote_heads(&origin).contains("shprd/r1/S1"));
}

/// The state of an open run whose `T1` landed (or, with `drop`, was dropped).
fn open_run(repo: &Repo, drop: bool) -> RunState {
    let events = integrated_run(
        "r1",
        "T1",
        "shprd/r1/T1",
        &repo.layout().path(REPO_NAME, "r1", "T1"),
        1,
    );
    let mut state = RunState::fold(&events).unwrap_or_else(|err| panic!("fold: {err}"));
    if drop {
        state.tasks.get_mut("T1").map(|task| {
            std::sync::Arc::make_mut(task).status = shprd_core::state::TaskStatus::Dropped;
        });
    }
    state
}

fn ready() -> BTreeSet<String> {
    BTreeSet::from(["T1".to_string()])
}

#[test]
fn a_landed_task_has_its_origin_branch_planned_even_when_the_ledger_never_recorded_it() {
    let repo = Repo::new();
    let _origin = bare_origin(&repo);
    pushed_branch(&repo, "shprd/r1/T1", "t1.txt");
    integration_with(&repo, &["shprd/r1/T1"]);
    let state = open_run(&repo, false);
    let actions = sweep::landed_remote_branches(&repo.path, &repo.layout(), &state, &ready());
    assert_eq!(
        actions,
        vec![Action::DeleteRemoteBranch {
            branch: "shprd/r1/T1".to_string()
        }]
    );
    let outcomes = shprd_git::janitor::execute(&repo.path, &repo.layout(), &actions);
    assert!(outcomes.iter().all(|o| o.result.is_ok()), "{outcomes:?}");
    assert!(!remote_heads(&_origin).contains("shprd/r1/T1"));
}

#[test]
fn a_dropped_task_with_unmerged_commits_keeps_its_branches() {
    let repo = Repo::new();
    let _origin = bare_origin(&repo);
    pushed_branch(&repo, "shprd/r1/T1", "t1.txt");
    repo.git(&["checkout", "-q", "-b", "integration/m1", "main"]);
    repo.git(&["push", "-q", "origin", "integration/m1"]);
    repo.git(&["checkout", "-q", "main"]);
    let state = open_run(&repo, true);
    assert!(
        sweep::landed_remote_branches(&repo.path, &repo.layout(), &state, &ready()).is_empty(),
        "unmerged commits keep the origin branch"
    );
    let layout = repo.layout();
    let planned = vec![Action::DeleteBranch {
        task: "T1".to_string(),
        branch: "shprd/r1/T1".to_string(),
    }];
    let (run, kept) = sweep::keep_unlanded(&repo.path, &layout, &state, planned);
    assert!(run.is_empty(), "{run:?}");
    assert_eq!(kept.len(), 1, "{kept:?}");
}

#[test]
fn a_dropped_task_with_nothing_of_its_own_is_cleaned_on_origin() {
    let repo = Repo::new();
    let origin = bare_origin(&repo);
    repo.git(&["branch", "shprd/r1/T1", "main"]);
    repo.git(&["push", "-q", "origin", "shprd/r1/T1"]);
    repo.git(&["checkout", "-q", "-b", "integration/m1", "main"]);
    repo.git(&["push", "-q", "origin", "integration/m1"]);
    repo.git(&["checkout", "-q", "main"]);
    let state = open_run(&repo, true);
    let actions = sweep::landed_remote_branches(&repo.path, &repo.layout(), &state, &ready());
    let outcomes = shprd_git::janitor::execute(&repo.path, &repo.layout(), &actions);
    assert!(outcomes.iter().all(|o| o.result.is_ok()), "{outcomes:?}");
    assert!(!remote_heads(&origin).contains("shprd/r1/T1"));
}

#[test]
fn a_remote_branch_the_forge_already_deleted_counts_as_deleted() {
    let repo = Repo::new();
    let origin = bare_origin(&repo);
    pushed_branch(&repo, "shprd/r1/T1", "t1.txt");
    integration_with(&repo, &["shprd/r1/T1"]);
    git_in(&origin, &["branch", "-D", "shprd/r1/T1"]);
    let state = open_run(&repo, false);
    let actions = sweep::landed_remote_branches(&repo.path, &repo.layout(), &state, &ready());
    let outcomes = shprd_git::janitor::execute(&repo.path, &repo.layout(), &actions);
    assert!(outcomes.iter().all(|o| o.result.is_ok()), "{outcomes:?}");
    // The stale tracking ref is gone, so the next pass plans nothing.
    assert!(sweep::landed_remote_branches(&repo.path, &repo.layout(), &state, &ready()).is_empty());
}
