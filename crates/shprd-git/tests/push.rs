//! Pushes run the repository's pre-push hook: it gets the push deadline, not
//! the network one, and a push the remote does not need is never run.

mod support;

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use shprd_git::git::{Git, GitError};
use support::Repo;

fn with_origin() -> (Repo, tempfile::TempDir) {
    let repo = Repo::new();
    let bare = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(err) => panic!("tempdir: {err}"),
    };
    let url = bare.path().to_string_lossy().to_string();
    repo.git(&["init", "--bare", "-b", "main", &url]);
    repo.git(&["remote", "add", "origin", &url]);
    (repo, bare)
}

fn hook(repo: &Repo, body: &str) {
    let path = repo.path.join(".git/hooks/pre-push");
    if let Err(err) = std::fs::write(&path, format!("#!/bin/sh\n{body}\n")) {
        panic!("write hook: {err}");
    }
    if let Err(err) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)) {
        panic!("chmod hook: {err}");
    }
}

#[test]
fn a_slow_pre_push_hook_is_bounded_by_the_push_timeout() {
    let (repo, _bare) = with_origin();
    hook(&repo, "sleep 3");
    let tight = Git::new(&repo.path).with_push_timeout(Duration::from_secs(1));
    let err = match tight.push_branch(&[], "origin", "main", "main") {
        Ok(pushed) => panic!("the slow hook must time out, pushed={pushed}"),
        Err(err) => err,
    };
    assert!(
        matches!(&err, GitError::Spawn { source } if source.kind() == std::io::ErrorKind::TimedOut),
        "{err:?}"
    );
    let roomy = Git::new(&repo.path).with_push_timeout(Duration::from_secs(30));
    assert!(matches!(
        roomy.push_branch(&[], "origin", "main", "main"),
        Ok(true)
    ));
}

#[test]
fn a_push_the_remote_does_not_need_never_runs_the_hook() {
    let (repo, _bare) = with_origin();
    let git = Git::new(&repo.path);
    assert!(matches!(
        git.push_branch(&[], "origin", "main", "main"),
        Ok(true)
    ));
    // A hook that fails closed on empty stdin: git feeds it nothing when there
    // is nothing to push.
    hook(&repo, "read line || exit 1");
    assert!(matches!(
        git.push_branch(&[], "origin", "main", "main"),
        Ok(false)
    ));
    // A new commit does reach the hook, which gets its line and passes.
    repo.commit("more.txt", "more\n", "more");
    assert!(matches!(
        git.push_branch(&[], "origin", "main", "main"),
        Ok(true)
    ));
}
