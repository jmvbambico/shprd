//! Base syncs against real git: a bare `origin` moves, and the run's own
//! integration branch is the only thing written.

mod support;

use std::path::{Path, PathBuf};

use shprd_git::git::Git;
use shprd_git::integrate::{IntegrationWorktree, open_integration};
use shprd_git::sync::{self, SyncError, SyncOutcome};
use shprd_git::worktree::{self, Layout};

use support::{Repo, commit_in, git_in, head_in};

/// A repository whose `origin` is a bare repository inside the temp directory.
struct Fixture {
    repo: Repo,
    layout: Layout,
    origin: PathBuf,
}

impl Fixture {
    /// A repository on `main`, pushed to a fresh bare `origin`.
    fn new() -> Fixture {
        let repo = Repo::new();
        let origin = repo.path.parent().unwrap_or(&repo.path).join("origin.git");
        let text = origin.to_str().unwrap_or("origin.git").to_string();
        repo.git(&["init", "--bare", &text]);
        repo.git(&["remote", "add", "origin", &text]);
        repo.git(&["push", "origin", "main"]);
        let layout = repo.layout();
        Fixture {
            repo,
            layout,
            origin,
        }
    }

    /// The run's integration worktree, created on first call.
    fn integration(&self) -> IntegrationWorktree {
        match open_integration(&self.repo.path, &self.layout, "repo", "r1", "main") {
            Ok(int) => int,
            Err(err) => panic!("open integration: {err}"),
        }
    }

    /// Commits a change to `main` in the user's checkout and pushes it, which
    /// is what a pull request merged meanwhile does to the base.
    fn move_main(&self, file: &str, body: &str, message: &str) -> String {
        let sha = commit_in(&self.repo.path, file, body, message);
        self.repo.git(&["push", "origin", "main"]);
        sha
    }

    /// The commits `origin/main` holds.
    fn origin_main(&self) -> String {
        git_in(&self.origin, &["rev-parse", "refs/heads/main"])
    }

    /// Moves `main` on the bare origin only, as a merge at the forge does.
    ///
    /// Nothing here pushes, so the repository's own remote-tracking ref keeps
    /// pointing at the old base: only a fetch can learn about the new one.
    fn move_origin_main(&self, file: &str, body: &str, message: &str) -> String {
        let sha = commit_in(&self.repo.path, file, body, message);
        // The objects reach the remote through a ref nobody tracks, so the
        // repository's own `refs/remotes/origin/main` stays where it was.
        let to_tmp = format!("{sha}:refs/tmp/{sha}");
        git_in(&self.repo.path, &["push", "origin", &to_tmp]);
        git_in(&self.origin, &["update-ref", "refs/heads/main", &sha]);
        sha
    }
}

/// Runs `sync` and returns its outcome, failing the test on error.
fn synced(int: &IntegrationWorktree) -> SyncOutcome {
    match sync::sync_base(int, "main") {
        Ok(outcome) => outcome,
        Err(err) => panic!("sync must succeed: {err}"),
    }
}

/// Runs `sync` and returns its error, failing the test on success.
fn refused(int: &IntegrationWorktree) -> SyncError {
    match sync::sync_base(int, "main") {
        Ok(outcome) => panic!("sync must be refused, got {outcome:?}"),
        Err(err) => err,
    }
}

/// True when a merge is in progress in `dir`.
fn merging(dir: &Path) -> bool {
    Git::new(dir)
        .run(&["rev-parse", "--verify", "--quiet", "MERGE_HEAD"])
        .is_ok()
}

#[test]
fn a_moved_base_is_merged_in_with_a_merge_commit() {
    let fixture = Fixture::new();
    let int = fixture.integration();
    let own = commit_in(&int.path, "src/int.txt", "int\n", "the task's work");
    let moved = fixture.move_main("src/base.txt", "base\n", "a merged pull request");

    match synced(&int) {
        SyncOutcome::Merged { base_sha, int_sha } => {
            assert_eq!(base_sha, moved, "the base commit merged in is named");
            assert_eq!(int_sha, head_in(&int.path), "the new head is the merge");
            let parents = git_in(&int.path, &["log", "-1", "--format=%P"]);
            assert_eq!(
                parents.split(' ').count(),
                2,
                "a merge commit, not a rebase: {parents}"
            );
        }
        other => panic!("expected a merge, got {other:?}"),
    }
    let base = std::fs::read_to_string(int.path.join("src/base.txt")).unwrap_or_default();
    assert_eq!(base, "base\n", "the base's work is in the branch");
    assert_eq!(
        git_in(&int.path, &["rev-parse", "HEAD^1"]),
        own,
        "the run's own head is the merge's first parent, id unchanged"
    );
    assert!(!merging(&int.path), "nothing left half-merged");
}

#[test]
fn a_conflicting_base_is_aborted_and_named() {
    let fixture = Fixture::new();
    let int = fixture.integration();
    commit_in(
        &int.path,
        "a.txt",
        "the task's version\n",
        "the task's work",
    );
    let before = head_in(&int.path);
    fixture.move_main("a.txt", "the base's version\n", "a merged pull request");

    match refused(&int) {
        SyncError::Conflict { files, path, .. } => {
            assert_eq!(files, vec!["a.txt".to_string()], "the file is named");
            assert_eq!(
                path, int.path,
                "the advice names the worktree to resolve in"
            );
        }
        other => panic!("expected a conflict, got {other:?}"),
    }
    assert_eq!(head_in(&int.path), before, "the head must not move");
    assert_eq!(
        git_in(&int.path, &["status", "--porcelain"]),
        "",
        "the worktree must be clean again"
    );
    assert!(!merging(&int.path), "no merge may be left in progress");
}

#[test]
fn a_sync_never_writes_the_base() {
    let fixture = Fixture::new();
    let int = fixture.integration();
    let moved = fixture.move_main("src/base.txt", "base\n", "a merged pull request");
    synced(&int);
    assert_eq!(
        fixture.origin_main(),
        moved,
        "the base is where the forge left it"
    );
    assert_eq!(
        fixture.repo.head_sha(),
        moved,
        "the user's checkout is untouched"
    );
}

#[test]
fn an_unmoved_base_is_up_to_date_and_moves_nothing() {
    let fixture = Fixture::new();
    let int = fixture.integration();
    let before = head_in(&int.path);
    match synced(&int) {
        SyncOutcome::UpToDate { head } => assert_eq!(head, before),
        other => panic!("expected up to date, got {other:?}"),
    }
    // A second sync after a merge that already happened moves nothing either.
    fixture.move_main("src/base.txt", "base\n", "a merged pull request");
    assert!(matches!(synced(&int), SyncOutcome::Merged { .. }));
    let after = head_in(&int.path);
    match synced(&int) {
        SyncOutcome::UpToDate { head } => assert_eq!(head, after),
        other => panic!("expected up to date, got {other:?}"),
    }
}

#[test]
fn a_dirty_integration_worktree_is_refused() {
    let fixture = Fixture::new();
    let int = fixture.integration();
    if let Err(err) = std::fs::write(int.path.join("stray.txt"), "stray\n") {
        panic!("write stray: {err}");
    }
    match refused(&int) {
        SyncError::Dirty { path } => assert_eq!(path, int.path),
        other => panic!("expected a dirty refusal, got {other:?}"),
    }
}

#[test]
fn base_moved_reads_the_tracking_ref_without_fetching() {
    let fixture = Fixture::new();
    let int = fixture.integration();
    let git = Git::new(&int.path);
    match sync::base_moved(&git, "main") {
        Ok(moved) => assert!(!moved, "a fresh branch is level with the base"),
        Err(err) => panic!("base_moved: {err}"),
    }
    fixture.move_main("src/base.txt", "base\n", "a merged pull request");
    // No sync yet, and no fetch: the tracking ref is what the push updated.
    match sync::base_moved(&git, "main") {
        Ok(moved) => assert!(moved, "the base moved under the run"),
        Err(err) => panic!("base_moved: {err}"),
    }
    synced(&int);
    match sync::base_moved(&git, "main") {
        Ok(moved) => assert!(!moved, "a synced branch is level with the base"),
        Err(err) => panic!("base_moved: {err}"),
    }
    match sync::base_moved(&git, "no-such-branch") {
        Ok(moved) => assert!(!moved, "a base nobody fetched says nothing"),
        Err(err) => panic!("base_moved: {err}"),
    }
}

#[test]
fn refresh_base_picks_up_a_base_only_the_remote_has() {
    let fixture = Fixture::new();
    let int = fixture.integration();
    let git = Git::new(&int.path);
    let moved = fixture.move_origin_main("src/base.txt", "base\n", "a merged pull request");
    match sync::base_moved(&git, "main") {
        Ok(moved) => assert!(!moved, "the local tracking ref has not seen the new base"),
        Err(err) => panic!("base_moved: {err}"),
    }
    sync::refresh_base(&git, "main");
    match sync::base_moved(&git, "main") {
        Ok(moved) => assert!(moved, "the refresh fetched the remote's newer base"),
        Err(err) => panic!("base_moved: {err}"),
    }
    assert_eq!(fixture.origin_main(), moved, "the fetch wrote nothing else");
}

#[test]
fn refresh_base_is_silent_when_the_remote_is_unreachable() {
    let fixture = Fixture::new();
    let int = fixture.integration();
    let git = Git::new(&int.path);
    fixture
        .repo
        .git(&["remote", "set-url", "origin", "/nonexistent/origin.git"]);
    // Offline or without an `origin`, the hint still reads the local ref.
    sync::refresh_base(&git, "main");
    match sync::base_moved(&git, "main") {
        Ok(moved) => assert!(!moved, "a failed fetch changes no verdict"),
        Err(err) => panic!("base_moved: {err}"),
    }
}

#[test]
fn a_new_worktree_base_is_the_synced_tip_when_the_remote_is_ahead() {
    let fixture = Fixture::new();
    let git = Git::new(&fixture.repo.path);
    assert_eq!(sync::freshest_base(&git, "main"), "main", "nothing moved");
    let moved = fixture.move_origin_main("src/landed.txt", "landed\n", "merged on the forge");
    // The user's checkout has not seen that landing.
    git_in(&fixture.repo.path, &["reset", "--hard", "HEAD~1"]);
    assert_eq!(sync::freshest_base(&git, "main"), moved);
    // A local base strictly ahead of the remote (unpushed work) is kept.
    git_in(&fixture.repo.path, &["merge", "-q", "--ff-only", &moved]);
    commit_in(&fixture.repo.path, "src/own.txt", "own\n", "local work");
    assert_eq!(sync::freshest_base(&git, "main"), "main");
    // A local base apart from the remote (a re-written copy) is not a base.
    git_in(&fixture.repo.path, &["reset", "--hard", "HEAD~2"]);
    commit_in(
        &fixture.repo.path,
        "src/landed.txt",
        "copy\n",
        "copy of the landing",
    );
    assert_eq!(sync::freshest_base(&git, "main"), moved);
}

/// The reproduction from SHP-18: a local integration branch holds copies of
/// work under new SHAs while origin landed it as a squash. A new attempt is cut
/// from origin's tip, so its merge base with `origin/main` is that tip and its
/// diff holds only the task's own work.
#[test]
fn an_attempt_cut_after_a_squash_landing_holds_only_its_own_work() {
    let fixture = Fixture::new();
    let repo = &fixture.repo.path;
    // Two task commits land locally on main (copies under local SHAs)...
    commit_in(repo, "src/a.txt", "a\n", "task one, first");
    commit_in(repo, "src/b.txt", "b\n", "task one, second");
    // ...while origin gets them as a single squash commit.
    git_in(repo, &["checkout", "-q", "-b", "squash", "origin/main"]);
    commit_in(repo, "src/a.txt", "a\n", "task one (squash)");
    commit_in(repo, "src/b.txt", "b\n", "task one (squash b)");
    git_in(repo, &["reset", "--soft", "origin/main"]);
    git_in(repo, &["commit", "-q", "-m", "task one (#1)"]);
    let squash = head_in(repo);
    git_in(repo, &["push", "-q", "origin", "squash:main"]);
    git_in(repo, &["checkout", "-q", "main"]);
    git_in(repo, &["branch", "-D", "squash"]);
    assert_ne!(head_in(repo), squash, "main is apart from origin/main");

    let created = match worktree::create(repo, &fixture.layout, "r2", "T1", "main") {
        Ok(created) => created,
        Err(err) => panic!("create: {err}"),
    };
    assert_eq!(created.base_sha, squash, "cut from origin's tip");
    commit_in(&created.path, "src/own.txt", "own\n", "the task's work");
    let git = Git::new(repo);
    let base = match sync::attempt_base(&git, "main", &created.branch, false) {
        Ok(base) => base,
        Err(err) => panic!("attempt_base: {err}"),
    };
    assert_eq!(base, squash, "merge base with origin/main is its tip");
    let files = git_in(
        &created.path,
        &["diff", "--name-only", &format!("{base}..HEAD")],
    );
    assert_eq!(files, "src/own.txt", "only the task's work");
}

/// A sync that merged the base, followed by the release the tick does, leaves
/// the worktree detached at the branch tip; the next open re-attaches it.
#[test]
fn a_synced_and_released_worktree_opens_again_on_its_branch() {
    let fixture = Fixture::new();
    let int = fixture.integration();
    commit_in(&int.path, "src/int.txt", "int\n", "the task's work");
    fixture.move_main("src/base.txt", "base\n", "a merged pull request");
    let int_sha = match synced(&int) {
        SyncOutcome::Merged { int_sha, .. } => int_sha,
        other => panic!("expected a merge, got {other:?}"),
    };
    if let Err(err) = shprd_git::integrate::release_integration(&int) {
        panic!("release: {err}");
    }
    assert_eq!(Git::new(&int.path).current_branch().ok(), Some(None));
    assert_eq!(head_in(&int.path), int_sha);

    let again = fixture.integration();
    assert!(!again.created);
    assert_eq!(
        Git::new(&again.path).current_branch().ok(),
        Some(Some("shprd/r1/int".to_string()))
    );
}

#[test]
fn tip_in_base_is_true_only_once_the_remote_base_holds_the_tip() {
    let fixture = Fixture::new();
    let git = Git::new(&fixture.repo.path);
    let tip = commit_in(
        &fixture.repo.path,
        "src/work.txt",
        "work\n",
        "the run's work",
    );
    assert!(
        !sync::tip_in_base(&git, "main", &tip),
        "the tip is only local so far"
    );
    fixture.repo.git(&["push", "origin", "main"]);
    assert!(
        sync::tip_in_base(&git, "main", &tip),
        "origin's base now holds the tip"
    );
    assert!(!sync::tip_in_base(&git, "no-such-branch", &tip));
}
