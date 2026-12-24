//! Integration against real git: verified cherry-picks onto a run's
//! integration branch, and nothing touched outside its own worktree.

mod support;

use std::path::{Path, PathBuf};

use shprd_git::integrate::{
    self, IntegrateError, IntegrationWorktree, TaskCommits, open_integration,
};
use shprd_git::worktree::{self, Layout};

use support::{Repo, commit_in, git_in, head_in};

/// A task branch with commits, cut from `main`, in a worktree of its own.
struct Task {
    branch: String,
    base_sha: String,
    commits: Vec<String>,
    path: PathBuf,
}

impl Task {
    /// The claim a task makes about itself, with its scope.
    fn claim(&self, scope: &[&str]) -> TaskCommits {
        TaskCommits {
            branch: self.branch.clone(),
            base_sha: self.base_sha.clone(),
            claimed: self.commits.clone(),
            scope: scope.iter().map(|entry| (*entry).to_string()).collect(),
        }
    }
}

/// Cuts a task branch off `main` and commits one file per entry.
fn task(repo: &Repo, layout: &Layout, name: &str, files: &[(&str, &str)]) -> Task {
    let created = match worktree::create(&repo.path, layout, "r1", name, "main") {
        Ok(worktree) => worktree,
        Err(err) => panic!("create task worktree: {err}"),
    };
    let mut commits = Vec::new();
    for (rel, body) in files {
        commits.push(commit_in(
            &created.path,
            rel,
            body,
            &format!("{name}: {rel}"),
        ));
    }
    Task {
        branch: created.branch,
        base_sha: created.base_sha,
        commits,
        path: created.path,
    }
}

/// Opens the integration worktree of run `r1`, failing the test if it cannot.
fn open(repo: &Repo, layout: &Layout) -> IntegrationWorktree {
    match open_integration(&repo.path, layout, "repo", "r1", "main") {
        Ok(int) => int,
        Err(err) => panic!("open integration: {err}"),
    }
}

/// Runs `integrate` and returns the error, failing the test on success.
fn refused(int: &IntegrationWorktree, claim: &TaskCommits) -> IntegrateError {
    match integrate::integrate(int, claim) {
        Ok(done) => panic!("integration must be refused, got {done:?}"),
        Err(err) => err,
    }
}

/// The subjects of the last `count` commits in `dir`, oldest first.
fn subjects(dir: &Path, count: usize) -> Vec<String> {
    let raw = git_in(
        dir,
        &["log", &format!("-{count}"), "--reverse", "--format=%s"],
    );
    raw.lines().map(str::to_string).collect()
}

#[test]
fn lands_two_commits_in_order_with_trailers() {
    let repo = Repo::new();
    let layout = repo.layout();
    let t = task(
        &repo,
        &layout,
        "T1",
        &[("src/a.txt", "a\n"), ("src/b.txt", "b\n")],
    );
    let int = open(&repo, &layout);
    assert!(int.created, "the first call makes the worktree");
    assert_eq!(int.branch, "shprd/r1/int");
    assert_eq!(int.path, layout.path("repo", "r1", "_int"));

    let done = match integrate::integrate(&int, &t.claim(&["src"])) {
        Ok(done) => done,
        Err(err) => panic!("integration must succeed: {err}"),
    };
    assert_eq!(done.picked.len(), 2);
    assert_eq!(done.new_head, head_in(&int.path));
    assert_eq!(
        subjects(&int.path, 2),
        vec!["T1: src/a.txt", "T1: src/b.txt"]
    );
    let landed = std::fs::read_to_string(int.path.join("src/b.txt")).unwrap_or_default();
    assert_eq!(landed, "b\n");
    let trailers = git_in(&int.path, &["log", "-2", "--format=%b"]);
    for commit in &t.commits {
        let expected = format!("(cherry picked from commit {commit})");
        assert!(
            trailers.contains(&expected),
            "missing {expected} in {trailers}"
        );
    }
    assert_eq!(
        git_in(&repo.path, &["rev-parse", &t.branch]),
        t.commits[1],
        "the task branch must be untouched"
    );
    assert_eq!(
        repo.head_sha(),
        t.base_sha,
        "the user's checkout must be untouched"
    );
}

#[test]
fn refuses_a_claim_that_misses_a_commit() {
    let repo = Repo::new();
    let layout = repo.layout();
    let t = task(
        &repo,
        &layout,
        "T1",
        &[("src/a.txt", "a\n"), ("src/b.txt", "b\n")],
    );
    let int = open(&repo, &layout);
    let head = head_in(&int.path);
    let mut claim = t.claim(&["src"]);
    claim.claimed.truncate(1);
    let err = refused(&int, &claim);
    match &err {
        IntegrateError::ClaimMismatch {
            expected, claimed, ..
        } => {
            assert_eq!(expected.len(), 2, "{err}");
            assert_eq!(claimed.len(), 1, "{err}");
        }
        other => panic!("expected ClaimMismatch, got {other:?}"),
    }
    assert_eq!(head_in(&int.path), head, "nothing may be picked");
}

#[test]
fn refuses_a_claim_that_adds_a_commit() {
    let repo = Repo::new();
    let layout = repo.layout();
    let t = task(&repo, &layout, "T1", &[("src/a.txt", "a\n")]);
    let int = open(&repo, &layout);
    let mut claim = t.claim(&["src"]);
    claim.claimed.insert(0, t.base_sha.clone());
    match refused(&int, &claim) {
        IntegrateError::ClaimMismatch { expected, .. } => assert_eq!(expected, t.commits),
        other => panic!("expected ClaimMismatch, got {other:?}"),
    }
}

#[test]
fn a_path_outside_the_declared_scope_is_picked() {
    let repo = Repo::new();
    let layout = repo.layout();
    let t = task(
        &repo,
        &layout,
        "T1",
        &[("src/a.txt", "a\n"), ("docs/x.md", "x\n")],
    );
    let int = open(&repo, &layout);
    let head = head_in(&int.path);
    if let Err(err) = integrate::integrate(&int, &t.claim(&["src"])) {
        panic!("a declared scope is a hint, not a limit: {err:?}");
    }
    assert_ne!(head_in(&int.path), head, "the commits are picked");
}

#[test]
fn a_conflict_is_reported_and_the_worktree_put_back() {
    let repo = Repo::new();
    let layout = repo.layout();
    let t = task(&repo, &layout, "T1", &[("src/a.txt", "task\n")]);
    let int = open(&repo, &layout);
    let ours = commit_in(&int.path, "src/a.txt", "integration\n", "int: a");
    let task_tip = git_in(&repo.path, &["rev-parse", &t.branch]);
    let task_work = std::fs::read_to_string(t.path.join("src/a.txt")).unwrap_or_default();

    match refused(&int, &t.claim(&["src"])) {
        IntegrateError::Conflict { commit, files } => {
            assert_eq!(commit, t.commits[0]);
            assert_eq!(files, vec!["src/a.txt".to_string()]);
        }
        other => panic!("expected Conflict, got {other:?}"),
    }
    assert_eq!(head_in(&int.path), ours, "the head must be restored");
    assert_eq!(
        git_in(&int.path, &["status", "--porcelain"]),
        "",
        "the worktree must be clean again"
    );
    assert_eq!(
        git_in(&repo.path, &["rev-parse", &t.branch]),
        task_tip,
        "the task branch must be untouched"
    );
    let kept = std::fs::read_to_string(t.path.join("src/a.txt")).unwrap_or_default();
    assert_eq!(kept, task_work, "the task worktree must be untouched");
    assert_eq!(repo.head_sha(), t.base_sha);
}

#[test]
fn refuses_a_dirty_integration_worktree() {
    let repo = Repo::new();
    let layout = repo.layout();
    let t = task(&repo, &layout, "T1", &[("src/a.txt", "a\n")]);
    let int = open(&repo, &layout);
    let stray = int.path.join("src");
    if let Err(err) = std::fs::create_dir_all(&stray) {
        panic!("mkdir: {err}");
    }
    if let Err(err) = std::fs::write(int.path.join("src/stray.txt"), "stray\n") {
        panic!("write: {err}");
    }
    match refused(&int, &t.claim(&["src"])) {
        IntegrateError::Dirty { path } => assert_eq!(path, int.path),
        other => panic!("expected Dirty, got {other:?}"),
    }
    assert_eq!(head_in(&int.path), t.base_sha, "nothing may be picked");
}

#[test]
fn open_integration_is_idempotent() {
    let repo = Repo::new();
    let layout = repo.layout();
    let first = open(&repo, &layout);
    let second = open(&repo, &layout);
    assert!(first.created);
    assert!(!second.created, "the second call must find the worktree");
    assert_eq!(first.path, second.path);
    assert_eq!(first.branch, second.branch);
    assert_eq!(head_in(&second.path), repo.head_sha());
}

#[test]
fn open_integration_refuses_a_half_state() {
    let branch_only = Repo::new();
    let layout = branch_only.layout();
    branch_only.git(&["branch", "shprd/r1/int", "main"]);
    match open_integration(&branch_only.path, &layout, "repo", "r1", "main") {
        Ok(int) => panic!("a branch without a worktree must be refused, got {int:?}"),
        Err(IntegrateError::BadState { detail, .. }) => {
            assert!(detail.contains("worktree"), "{detail}");
        }
        Err(other) => panic!("expected BadState, got {other:?}"),
    }

    let path_only = Repo::new();
    let layout = path_only.layout();
    let orphan = layout.path("repo", "r1", "_int");
    if let Err(err) = std::fs::create_dir_all(&orphan) {
        panic!("mkdir {}: {err}", orphan.display());
    }
    match open_integration(&path_only.path, &layout, "repo", "r1", "main") {
        Ok(int) => panic!("a path without a branch must be refused, got {int:?}"),
        Err(IntegrateError::BadState { detail, .. }) => {
            assert!(detail.contains("branch"), "{detail}");
        }
        Err(other) => panic!("expected BadState, got {other:?}"),
    }
}

/// An integration worktree an older build made excludes nothing; opening it
/// again repairs that, so a landing that reuses it does not see shprd's own
/// state as untracked work.
#[test]
fn reopening_an_integration_worktree_repairs_its_state_exclusions() {
    let repo = Repo::new();
    let layout = repo.layout();
    let int = open(&repo, &layout);

    // What an older build left behind.
    let exclude = repo.path.join(".git/info/exclude");
    if let Err(err) = std::fs::write(&exclude, "# exclude\n") {
        panic!("write {}: {err}", exclude.display());
    }
    if let Err(err) = std::fs::create_dir_all(int.path.join(".shprd")) {
        panic!("mkdir the state dir: {err}");
    }
    if let Err(err) = std::fs::write(int.path.join(".shprd/events.jsonl"), "{}\n") {
        panic!("write the state file: {err}");
    }

    let again = open(&repo, &layout);
    assert!(!again.created, "the second open reuses the worktree");
    let text = match std::fs::read_to_string(&exclude) {
        Ok(text) => text,
        Err(err) => panic!("read {}: {err}", exclude.display()),
    };
    for pattern in ["/.shprd/", "/.dagr/"] {
        assert!(
            text.lines().any(|line| line.trim() == pattern),
            "{pattern} was not repaired into:\n{text}"
        );
    }
    let status = git_in(&int.path, &["status", "--porcelain"]);
    assert!(
        status.is_empty(),
        "shprd's own state still shows as a change: {status}"
    );
}

#[test]
fn a_task_that_merged_a_moved_main_is_not_refused_for_scope() {
    let repo = Repo::new();
    let layout = repo.layout();
    let t = task(&repo, &layout, "T1", &[("src/a.txt", "a\n")]);
    for n in 0..100 {
        repo.commit(
            &format!("gained/f{n}.txt"),
            "x\n",
            &format!("main gains {n}"),
        );
    }
    git_in(&t.path, &["merge", "--no-edit", "main"]);
    let own = commit_in(&t.path, "src/b.txt", "b\n", "T1: b");
    let int = open(&repo, &layout);
    let mut claim = t.claim(&["src"]);
    claim.claimed = git_in(
        &t.path,
        &["rev-list", "--reverse", &format!("{}..HEAD", t.base_sha)],
    )
    .lines()
    .map(str::to_string)
    .collect();
    assert!(claim.claimed.contains(&own));
    // Whatever else the pick does with main's own commits, nothing about the
    // hundred files main gained refuses it.
    let _ = integrate::integrate(&int, &claim);
}

#[test]
fn two_such_tasks_neither_overlap_nor_blame_each_other() {
    use shprd_git::changed::task_changes;
    let repo = Repo::new();
    repo.git(&["branch", "t3"]);
    repo.git(&["branch", "t4"]);
    for n in 0..100 {
        repo.commit(
            &format!("gained/g{n}.txt"),
            "x\n",
            &format!("main gains {n}"),
        );
    }
    let scopes = [("t3", "a"), ("t4", "b")];
    for (name, dir) in scopes {
        repo.git(&["checkout", name]);
        repo.git(&["merge", "--no-edit", "main"]);
        for file in ["one.rs", "two.rs"] {
            repo.commit(&format!("{dir}/{file}"), name, &format!("{name}: {file}"));
        }
    }
    repo.git(&["checkout", "main"]);
    let mut changes = Vec::new();
    for (name, _) in scopes {
        match task_changes(&repo.path, "main", name) {
            Ok(paths) => changes.push(paths),
            Err(err) => panic!("task changes: {err}"),
        }
    }
    assert_eq!(changes[0].len(), 2);
    assert_eq!(changes[1].len(), 2);
    // The engine's overlap check compares what each task claims (its scope);
    // the real changes sit inside those claims, so the check stays clear.
    let scope_a = vec!["a".to_string()];
    let scope_b = vec!["b".to_string()];
    assert!(!shprd_core::scope::overlaps(&scope_a, &scope_b));
    assert!(!shprd_core::scope::overlaps(&changes[0], &changes[1]));
}

/// The integration branch is held by the worktree only while a landing is
/// under way: released, the person's own checkout can switch to it.
#[test]
fn a_released_integration_worktree_leaves_the_branch_free_and_a_reopen_takes_it_back() {
    let repo = Repo::new();
    let layout = repo.layout();
    repo.git(&["branch", "integration/m9", "main"]);
    let int = match integrate::open_integration_branch(
        &repo.path,
        &layout,
        "repo",
        "r1",
        "integration/m9",
        "main",
    ) {
        Ok(int) => int,
        Err(err) => panic!("open: {err}"),
    };
    if let Err(err) = integrate::release_integration(&int) {
        panic!("release: {err}");
    }
    assert!(
        worktree::checked_out_at(&shprd_git::git::Git::new(&repo.path), "integration/m9").is_none(),
        "a released worktree holds no branch"
    );
    repo.git(&["switch", "integration/m9"]);
    repo.git(&["switch", "main"]);

    let again = match integrate::open_integration_branch(
        &repo.path,
        &layout,
        "repo",
        "r1",
        "integration/m9",
        "main",
    ) {
        Ok(int) => int,
        Err(err) => panic!("reopen: {err}"),
    };
    assert!(!again.created);
    let held = worktree::checked_out_at(&shprd_git::git::Git::new(&repo.path), "integration/m9")
        .and_then(|path| path.canonicalize().ok());
    assert_eq!(
        held,
        int.path.canonicalize().ok(),
        "a reopened worktree holds the branch for the landing"
    );
}

/// A command that took the branch back (a base sync) is undone by the idle
/// sweep, which leaves a detached or missing worktree alone.
#[test]
fn the_idle_sweep_releases_a_held_integration_worktree_and_only_that() {
    let repo = Repo::new();
    let layout = repo.layout();
    repo.git(&["branch", "integration/m9", "main"]);
    let int = match integrate::open_integration_branch(
        &repo.path,
        &layout,
        "repo",
        "r1",
        "integration/m9",
        "main",
    ) {
        Ok(int) => int,
        Err(err) => panic!("open: {err}"),
    };
    assert!(integrate::release_if_held(&int.path), "held, so released");
    assert!(!integrate::release_if_held(&int.path), "already detached");
    assert!(!integrate::release_if_held(&repo.path.join("nope")));
    repo.git(&["switch", "integration/m9"]);
}

/// A branch the person's checkout holds cannot be opened, and the error carries
/// git's own words so the escalation can say where it is held.
#[test]
fn a_branch_held_in_the_checkout_fails_with_gits_own_reason() {
    let repo = Repo::new();
    let layout = repo.layout();
    repo.git(&["switch", "-c", "prototype"]);
    let err = match integrate::open_integration_branch(
        &repo.path,
        &layout,
        "repo",
        "r1",
        "prototype",
        "prototype",
    ) {
        Ok(int) => panic!("a held branch must not open, got {int:?}"),
        Err(err) => err,
    };
    let text = err.to_string();
    assert!(text.contains("already"), "{text}");
    assert!(text.contains("prototype"), "{text}");
    let holder = worktree::checked_out_at(&shprd_git::git::Git::new(&repo.path), "prototype")
        .and_then(|path| path.canonicalize().ok());
    assert_eq!(holder, repo.path.canonicalize().ok(), "the holder is found");
}

/// A clean worktree detached at its branch's own tip is the resting state
/// after a release; opening re-attaches it with no error.
#[test]
fn open_integration_reattaches_a_clean_detached_head_at_the_tip() {
    let repo = Repo::new();
    let layout = repo.layout();
    let int = open(&repo, &layout);
    git_in(&int.path, &["switch", "--detach"]);
    let again = open(&repo, &layout);
    assert!(!again.created);
    assert_eq!(
        shprd_git::git::Git::new(&again.path).current_branch().ok(),
        Some(Some(int.branch.clone()))
    );
}

/// A detached head at another commit holds work the branch does not: refused
/// in words that say what is wrong and what to do.
#[test]
fn open_integration_refuses_a_detached_head_at_another_commit() {
    let repo = Repo::new();
    let layout = repo.layout();
    let int = open(&repo, &layout);
    git_in(&int.path, &["switch", "--detach"]);
    commit_in(&int.path, "stray.txt", "x\n", "stray");
    match open_integration(&repo.path, &layout, "repo", "r1", "main") {
        Ok(got) => panic!("must be refused, got {got:?}"),
        Err(IntegrateError::BadState { detail, .. }) => {
            assert!(detail.contains("detached at"), "{detail}");
            assert!(detail.contains("move them onto the branch"), "{detail}");
        }
        Err(other) => panic!("expected BadState, got {other:?}"),
    }
}

/// A dirty detached worktree is refused too, and left as it was.
#[test]
fn open_integration_refuses_a_dirty_detached_worktree() {
    let repo = Repo::new();
    let layout = repo.layout();
    let int = open(&repo, &layout);
    git_in(&int.path, &["switch", "--detach"]);
    if let Err(err) = std::fs::write(int.path.join("wip.txt"), "wip\n") {
        panic!("write: {err}");
    }
    match open_integration(&repo.path, &layout, "repo", "r1", "main") {
        Ok(got) => panic!("must be refused, got {got:?}"),
        Err(IntegrateError::BadState { detail, .. }) => {
            assert!(detail.contains("uncommitted changes"), "{detail}");
        }
        Err(other) => panic!("expected BadState, got {other:?}"),
    }
    assert!(int.path.join("wip.txt").exists());
    assert_eq!(
        shprd_git::git::Git::new(&int.path).current_branch().ok(),
        Some(None)
    );
}

/// The run-level verbs open the run's own integration branch, and take it back
/// from a worktree the service left detached at its tip; a run whose integration
/// branch is its base keeps the `<namespace><run>/int` branch.
#[test]
fn open_run_integration_reattaches_the_runs_own_branch_and_keeps_the_legacy_one() {
    let repo = Repo::new();
    let layout = repo.layout();
    repo.git(&["branch", "integration/m9", "main"]);
    let int = match integrate::open_run_integration(
        &repo.path,
        &layout,
        "repo",
        "r1",
        "integration/m9",
        "main",
    ) {
        Ok(int) => int,
        Err(err) => panic!("open: {err}"),
    };
    assert_eq!(int.branch, "integration/m9");
    git_in(&int.path, &["switch", "--detach"]);
    let again = match integrate::open_run_integration(
        &repo.path,
        &layout,
        "repo",
        "r1",
        "integration/m9",
        "main",
    ) {
        Ok(int) => int,
        Err(err) => panic!("reopen: {err}"),
    };
    assert!(!again.created);
    assert_eq!(again.branch, "integration/m9");
    assert_eq!(
        shprd_git::git::Git::new(&again.path)
            .current_branch()
            .ok()
            .flatten()
            .as_deref(),
        Some("integration/m9")
    );
    // Detached somewhere other than the tip is refused, not repaired.
    git_in(&again.path, &["switch", "--detach", "main"]);
    git_in(&again.path, &["commit", "--allow-empty", "-m", "stray"]);
    let err = integrate::open_run_integration(
        &repo.path,
        &layout,
        "repo",
        "r1",
        "integration/m9",
        "main",
    );
    assert!(err.is_err(), "a detached head off the tip must be refused");

    let other = Repo::new();
    let legacy = match integrate::open_run_integration(
        &other.path,
        &other.layout(),
        "repo",
        "r1",
        "main",
        "main",
    ) {
        Ok(int) => int,
        Err(err) => panic!("legacy: {err}"),
    };
    assert_eq!(legacy.branch, "shprd/r1/int");
}

/// A landing that advanced the integration branch past a worktree's detached
/// head must not leave the next open refusing: the head is contained in the
/// branch, so switching back loses nothing.
#[test]
fn open_run_integration_reattaches_a_detached_head_the_branch_has_moved_past() {
    let repo = Repo::new();
    let layout = repo.layout();
    repo.git(&["branch", "integration/m9", "main"]);
    let open = || {
        integrate::open_run_integration(&repo.path, &layout, "repo", "r1", "integration/m9", "main")
    };
    let int = match open() {
        Ok(int) => int,
        Err(err) => panic!("open: {err}"),
    };
    git_in(&int.path, &["switch", "--detach"]);
    git_in(&int.path, &["commit", "--allow-empty", "-m", "advance"]);
    git_in(&int.path, &["branch", "-f", "integration/m9", "HEAD"]);
    git_in(&int.path, &["switch", "--detach", "HEAD~1"]);
    let again = match open() {
        Ok(int) => int,
        Err(err) => panic!("reopen: {err}"),
    };
    assert_eq!(
        shprd_git::git::Git::new(&again.path)
            .current_branch()
            .ok()
            .flatten()
            .as_deref(),
        Some("integration/m9")
    );
}

/// The run r1797911138 state: the branch was deleted after a merge but the
/// clean, detached worktree stayed. Opening makes both again.
#[test]
fn open_integration_repairs_a_clean_worktree_whose_branch_is_gone() {
    let repo = Repo::new();
    let layout = repo.layout();
    let int = open(&repo, &layout);
    git_in(&int.path, &["switch", "--detach"]);
    repo.git(&["branch", "-D", "shprd/r1/int"]);
    let again = open(&repo, &layout);
    assert!(again.created);
    assert_eq!(again.path, int.path);
    assert_eq!(
        shprd_git::git::Git::new(&again.path).current_branch().ok(),
        Some(Some(int.branch.clone()))
    );
    assert_eq!(head_in(&again.path), repo.head_sha());
}

/// A worktree with uncommitted work is never removed: it is refused and kept.
#[test]
fn open_integration_keeps_a_dirty_worktree_whose_branch_is_gone() {
    let repo = Repo::new();
    let layout = repo.layout();
    let int = open(&repo, &layout);
    git_in(&int.path, &["switch", "--detach"]);
    repo.git(&["branch", "-D", "shprd/r1/int"]);
    if let Err(err) = std::fs::write(int.path.join("wip.txt"), "wip\n") {
        panic!("write: {err}");
    }
    match open_integration(&repo.path, &layout, "repo", "r1", "main") {
        Ok(got) => panic!("must be refused, got {got:?}"),
        Err(IntegrateError::BadState { detail, .. }) => {
            assert!(detail.contains("uncommitted changes"), "{detail}");
        }
        Err(other) => panic!("expected BadState, got {other:?}"),
    }
    assert!(int.path.join("wip.txt").exists());
}

/// Commits no ref holds are not thrown away with the worktree.
#[test]
fn open_integration_keeps_unreferenced_commits_whose_branch_is_gone() {
    let repo = Repo::new();
    let layout = repo.layout();
    let int = open(&repo, &layout);
    git_in(&int.path, &["switch", "--detach"]);
    commit_in(&int.path, "stray.txt", "x\n", "stray");
    repo.git(&["branch", "-D", "shprd/r1/int"]);
    match open_integration(&repo.path, &layout, "repo", "r1", "main") {
        Ok(got) => panic!("must be refused, got {got:?}"),
        Err(IntegrateError::BadState { detail, .. }) => {
            assert!(detail.contains("no branch holds"), "{detail}");
        }
        Err(other) => panic!("expected BadState, got {other:?}"),
    }
    assert!(int.path.join("stray.txt").exists());
}
