//! Changed-path detection and the protected-path flag, against real git.

mod support;

use shprd_git::changed::{
    beyond_conflict_resolution, changed_paths, only_base_merged_since, protected_touches,
    task_changes,
};

use support::Repo;

/// A repo with a `topic` branch that edited, added, deleted and renamed files.
fn branched_repo() -> Repo {
    let repo = Repo::new();
    repo.commit("edited.txt", "one\n", "add edited");
    repo.commit("deleted.txt", "gone\n", "add deleted");
    repo.commit("old.txt", "rename me\n", "add old");
    repo.git(&["checkout", "-b", "topic"]);
    repo.commit("edited.txt", "two\n", "edit");
    repo.commit("added.txt", "new\n", "add");
    repo.git(&["rm", "--quiet", "deleted.txt"]);
    repo.git(&["mv", "old.txt", "new.txt"]);
    repo.git(&["commit", "-m", "delete and rename"]);
    repo
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

#[test]
fn lists_edited_added_deleted_and_both_sides_of_a_rename() {
    let repo = branched_repo();
    let paths = match changed_paths(&repo.path, "main", "topic") {
        Ok(paths) => paths,
        Err(err) => panic!("diff must succeed: {err}"),
    };
    let mut sorted = paths.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        strings(&[
            "added.txt",
            "deleted.txt",
            "edited.txt",
            "new.txt",
            "old.txt",
        ]),
    );
}

#[test]
fn an_empty_range_has_no_changed_paths() {
    let repo = Repo::new();
    let sha = repo.head_sha();
    let paths = match changed_paths(&repo.path, &sha, &sha) {
        Ok(paths) => paths,
        Err(err) => panic!("diff must succeed: {err}"),
    };
    assert!(paths.is_empty(), "{paths:?}");
}

/// Cuts `name` from `main`, lets `main` gain 120 files, then merges `main` into
/// the branch and edits two files of its own.
fn branch_that_merged_a_moved_main(repo: &Repo, name: &str, own: [&str; 2]) {
    repo.git(&["checkout", "-b", name, "main"]);
    repo.git(&["checkout", "main"]);
    for n in 0..120 {
        repo.commit(
            &format!("gained/f{n}.txt"),
            "x\n",
            &format!("main gains {n}"),
        );
    }
    repo.git(&["checkout", name]);
    repo.git(&["merge", "--no-edit", "main"]);
    for path in own {
        repo.commit(path, &format!("{name}\n"), &format!("{name}: {path}"));
    }
    repo.git(&["checkout", "main"]);
}

#[test]
fn a_task_that_merged_a_moved_main_changed_only_its_own_files() {
    let repo = Repo::new();
    let cut = repo.head_sha();
    branch_that_merged_a_moved_main(&repo, "t1", ["src/a.rs", "src/b.rs"]);
    let stale = match changed_paths(&repo.path, &cut, "t1") {
        Ok(paths) => paths,
        Err(err) => panic!("diff: {err}"),
    };
    assert!(stale.len() > 100, "from the cut commit main's files count");
    let paths = match task_changes(&repo.path, "main", "t1") {
        Ok(paths) => paths,
        Err(err) => panic!("task changes: {err}"),
    };
    let mut sorted = paths;
    sorted.sort();
    assert_eq!(sorted, strings(&["src/a.rs", "src/b.rs"]));
}

#[test]
fn two_tasks_that_each_merged_the_new_main_do_not_blame_each_other() {
    let repo = Repo::new();
    repo.git(&["branch", "t3"]);
    repo.git(&["branch", "t4"]);
    for n in 0..110 {
        repo.commit(
            &format!("gained/g{n}.txt"),
            "x\n",
            &format!("main gains {n}"),
        );
    }
    for (name, own) in [
        ("t3", ["a/one.rs", "a/two.rs"]),
        ("t4", ["b/one.rs", "b/two.rs"]),
    ] {
        repo.git(&["checkout", name]);
        repo.git(&["merge", "--no-edit", "main"]);
        for path in own {
            repo.commit(path, name, &format!("{name}: {path}"));
        }
    }
    repo.git(&["checkout", "main"]);
    for (name, scope) in [("t3", "a"), ("t4", "b")] {
        let paths = match task_changes(&repo.path, "main", name) {
            Ok(paths) => paths,
            Err(err) => panic!("task changes: {err}"),
        };
        assert_eq!(paths.len(), 2, "{name} changed two files");
        assert!(
            paths
                .iter()
                .all(|path| path.starts_with(&format!("{scope}/"))),
            "{name}: {paths:?}"
        );
    }
}

#[test]
fn a_path_with_the_same_content_as_the_base_is_not_the_tasks_change() {
    let repo = Repo::new();
    repo.git(&["checkout", "-b", "t1"]);
    repo.commit("same.txt", "same\n", "task writes same");
    repo.commit("mine.txt", "mine\n", "task writes mine");
    repo.git(&["checkout", "main"]);
    // main lands the same file independently (a squash), so the merge base lags.
    repo.commit("same.txt", "same\n", "main writes same");
    let paths = match task_changes(&repo.path, "main", "t1") {
        Ok(paths) => paths,
        Err(err) => panic!("task changes: {err}"),
    };
    assert_eq!(paths, strings(&["mine.txt"]));
}

#[test]
fn the_repos_own_list_and_the_built_ins_flag_undeclared_protected_paths() {
    let repo = Repo::new();
    repo.commit(
        ".agents/orchestration.yaml",
        "high_risk_paths:\n  - docs/\n",
        "protect docs",
    );
    repo.git(&["checkout", "-b", "t1"]);
    repo.commit("src/a.rs", "a\n", "work");
    repo.commit("docs/plan.md", "plan\n", "docs");
    repo.commit("AGENTS.md", "rules\n", "rules");
    repo.git(&["checkout", "main"]);
    let flagged = match protected_touches(&repo.path, None, "main", "t1", &strings(&["src"])) {
        Ok(paths) => paths,
        Err(err) => panic!("protected touches: {err}"),
    };
    assert_eq!(flagged, strings(&["AGENTS.md", "docs/plan.md"]));
    let declared =
        match protected_touches(&repo.path, None, "main", "t1", &strings(&["src", "docs"])) {
            Ok(paths) => paths,
            Err(err) => panic!("protected touches: {err}"),
        };
    assert_eq!(
        declared,
        strings(&["AGENTS.md"]),
        "a declared path is not flagged"
    );
}

/// The rule `task_changes` used before its tree diffs: a merge-base path is the
/// task's unless its blob at `branch` equals the base's or the tracking ref's.
fn by_blobs(repo: &Repo, base: &str, branch: &str) -> Vec<String> {
    let blob = |rev: &str, path: &str| {
        std::process::Command::new("git")
            .args(["rev-parse", "--verify", "--quiet", &format!("{rev}:{path}")])
            .current_dir(&repo.path)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let tracking = format!("refs/remotes/origin/{base}");
    let has_tracking = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", &tracking])
        .current_dir(&repo.path)
        .status()
        .is_ok_and(|status| status.success());
    let merge_base = repo.git(&["merge-base", base, branch]);
    let mut out: Vec<String> = changed_paths(&repo.path, &merge_base, branch)
        .unwrap_or_else(|err| panic!("diff: {err}"))
        .into_iter()
        .filter(|path| {
            let mine = blob(branch, path);
            let same = |rev: &str| blob(rev, path) == mine;
            !(same(base) || (has_tracking && same(&tracking)))
        })
        .collect();
    out.sort();
    out
}

fn sorted_task_changes(repo: &Repo, base: &str, branch: &str) -> Vec<String> {
    let mut paths =
        task_changes(&repo.path, base, branch).unwrap_or_else(|err| panic!("task changes: {err}"));
    paths.sort();
    paths
}

/// A task that edits, adds, deletes and renames, where `main` independently
/// lands one of its files as is and the tracking ref (when made) another.
fn mixed_repo() -> Repo {
    let repo = Repo::new();
    repo.commit("edited.txt", "one\n", "add edited");
    repo.commit("deleted.txt", "gone\n", "add deleted");
    repo.commit("old.txt", "rename me\n", "add old");
    repo.git(&["checkout", "-b", "t1"]);
    repo.commit("edited.txt", "two\n", "edit");
    repo.commit(
        "same-as-main.txt",
        "landed\n",
        "write a file main lands too",
    );
    repo.commit("same-as-origin.txt", "pushed\n", "write a file origin has");
    repo.commit("mine.txt", "mine\n", "own file");
    repo.git(&["rm", "--quiet", "deleted.txt"]);
    repo.git(&["mv", "old.txt", "new.txt"]);
    repo.git(&["commit", "-m", "delete and rename"]);
    repo.git(&["checkout", "main"]);
    repo.commit("same-as-main.txt", "landed\n", "main lands it");
    repo
}

#[test]
fn without_a_tracking_ref_every_path_that_differs_from_the_base_is_kept() {
    let repo = mixed_repo();
    let expected = strings(&[
        "deleted.txt",
        "edited.txt",
        "mine.txt",
        "new.txt",
        "old.txt",
        "same-as-origin.txt",
    ]);
    assert_eq!(sorted_task_changes(&repo, "main", "t1"), expected);
    assert_eq!(by_blobs(&repo, "main", "t1"), expected);
}

#[test]
fn the_tree_diffs_agree_with_the_blob_comparison_with_a_tracking_ref() {
    let repo = mixed_repo();
    // origin/main is main plus the file the task also wrote, as pushed by a
    // sibling that has not reached the local base yet.
    repo.git(&["checkout", "-b", "origin-main", "main"]);
    repo.commit("same-as-origin.txt", "pushed\n", "origin has it");
    let origin = repo.head_sha();
    repo.git(&["checkout", "main"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", &origin]);
    let expected = strings(&[
        "deleted.txt",
        "edited.txt",
        "mine.txt",
        "new.txt",
        "old.txt",
    ]);
    assert_eq!(by_blobs(&repo, "main", "t1"), expected);
    assert_eq!(sorted_task_changes(&repo, "main", "t1"), expected);
}

#[test]
fn a_merge_of_the_base_that_adds_nothing_of_the_tasks_own_is_not_a_change() {
    let repo = Repo::new();
    repo.git(&["checkout", "-b", "t1", "main"]);
    repo.commit("own.txt", "mine\n", "t1 own");
    let reviewed = repo.head_sha();
    repo.git(&["checkout", "main"]);
    repo.commit("other.txt", "theirs\n", "main moves");
    repo.git(&["checkout", "t1"]);
    repo.git(&["merge", "--no-edit", "main"]);
    let head = repo.head_sha();
    assert_ne!(reviewed, head);
    let only = only_base_merged_since(&repo.path, "main", &reviewed, &head)
        .unwrap_or_else(|err| panic!("{err}"));
    assert!(only, "only main was merged in");
}

#[test]
fn a_clean_merge_of_a_base_edit_next_to_the_tasks_own_lines_is_not_a_change() {
    let repo = Repo::new();
    repo.commit("shared.txt", "a\nb\nc\nd\ne\n", "shared");
    repo.git(&["checkout", "-b", "t1", "main"]);
    repo.commit("shared.txt", "a\nb\nc\nd\ne\nmine\n", "t1 own");
    let reviewed = repo.head_sha();
    repo.git(&["checkout", "main"]);
    repo.commit("shared.txt", "a\nb\nc\nd2\ne\n", "main edits nearby");
    repo.git(&["checkout", "t1"]);
    repo.git(&["merge", "--no-edit", "main"]);
    let head = repo.head_sha();
    let only = only_base_merged_since(&repo.path, "main", &reviewed, &head)
        .unwrap_or_else(|err| panic!("{err}"));
    assert!(only, "the base edit sits in the task's diff context only");
}

#[test]
fn a_commit_of_the_tasks_own_after_the_review_is_a_change() {
    let repo = Repo::new();
    repo.git(&["checkout", "-b", "t1", "main"]);
    repo.commit("own.txt", "mine\n", "t1 own");
    let reviewed = repo.head_sha();
    repo.commit("own.txt", "mine again\n", "t1 own again");
    let head = repo.head_sha();
    let only = only_base_merged_since(&repo.path, "main", &reviewed, &head)
        .unwrap_or_else(|err| panic!("{err}"));
    assert!(!only, "a plain commit is the task's own change");
}

#[test]
fn a_merge_that_comes_with_an_edit_of_the_tasks_own_is_a_change() {
    let repo = Repo::new();
    repo.git(&["checkout", "-b", "t1", "main"]);
    repo.commit("own.txt", "mine\n", "t1 own");
    let reviewed = repo.head_sha();
    repo.git(&["checkout", "main"]);
    repo.commit("other.txt", "theirs\n", "main moves");
    repo.git(&["checkout", "t1"]);
    repo.git(&["merge", "--no-edit", "main"]);
    // Amend the merge so it also rewrites the task's own file.
    std::fs::write(repo.path.join("own.txt"), "changed in the merge\n")
        .unwrap_or_else(|err| panic!("{err}"));
    repo.git(&["commit", "-a", "--amend", "--no-edit"]);
    let head = repo.head_sha();
    let only = only_base_merged_since(&repo.path, "main", &reviewed, &head)
        .unwrap_or_else(|err| panic!("{err}"));
    assert!(!only, "the task's own diff changed");
}

/// A task branch `t1` that rewrote `shared.txt`, and `main` moved on to rewrite
/// the same line, so merging `main` into `t1` clashes.
fn clashing_task(repo: &Repo) -> String {
    repo.commit("shared.txt", "base\n", "shared");
    repo.git(&["checkout", "-b", "t1", "main"]);
    repo.commit("shared.txt", "mine\n", "t1 own");
    repo.commit("own.txt", "own work\n", "t1 own file");
    let accepted = repo.head_sha();
    repo.git(&["checkout", "main"]);
    repo.commit("shared.txt", "theirs\n", "main moves");
    repo.commit("other.txt", "unrelated\n", "main moves too");
    repo.git(&["checkout", "t1"]);
    accepted
}

fn merge_resolving(repo: &Repo) {
    // The merge stops on the clash; the worker writes the resolution.
    let _ = std::process::Command::new("git")
        .args(["merge", "--no-edit", "main"])
        .current_dir(&repo.path)
        .output();
    repo.write("shared.txt", "mine and theirs\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "--no-edit"]);
}

#[test]
fn a_redo_that_only_merged_cleanly_has_nothing_beyond_the_merge() {
    let repo = Repo::new();
    repo.git(&["checkout", "-b", "t1", "main"]);
    repo.commit("own.txt", "own work\n", "t1 own file");
    let accepted = repo.head_sha();
    repo.git(&["checkout", "main"]);
    repo.commit("other.txt", "unrelated\n", "main moves");
    repo.git(&["checkout", "t1"]);
    repo.git(&["merge", "--no-edit", "main"]);
    let head = repo.head_sha();
    let delta = beyond_conflict_resolution(&repo.path, "main", &accepted, &head)
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(delta, Some(String::new()), "{delta:?}");
}

#[test]
fn a_resolution_the_worker_wrote_in_a_conflicted_file_is_part_of_the_delta() {
    let repo = Repo::new();
    let accepted = clashing_task(&repo);
    merge_resolving(&repo);
    let head = repo.head_sha();
    let delta = beyond_conflict_resolution(&repo.path, "main", &accepted, &head)
        .unwrap_or_else(|err| panic!("{err}"))
        .unwrap_or_else(|| panic!("a delta was expected"));
    assert!(delta.contains("shared.txt"), "{delta}");
    assert!(delta.contains("+mine and theirs"), "{delta}");
}

#[test]
fn a_redo_that_also_changed_other_code_shows_that_change() {
    let repo = Repo::new();
    let accepted = clashing_task(&repo);
    merge_resolving(&repo);
    repo.commit("own.txt", "own work, reworked\n", "also reworked");
    let head = repo.head_sha();
    let delta = beyond_conflict_resolution(&repo.path, "main", &accepted, &head)
        .unwrap_or_else(|err| panic!("{err}"))
        .unwrap_or_else(|| panic!("a delta was expected"));
    assert!(delta.contains("+own work, reworked"), "{delta}");
    assert!(
        !delta.contains("other.txt"),
        "main's own work is not the delta: {delta}"
    );
}

#[test]
fn a_redo_that_does_not_contain_the_accepted_head_cannot_be_judged() {
    let repo = Repo::new();
    let accepted = clashing_task(&repo);
    repo.git(&["checkout", "-b", "t2", "main"]);
    repo.commit("own.txt", "redone from scratch\n", "redo");
    let head = repo.head_sha();
    let delta = beyond_conflict_resolution(&repo.path, "main", &accepted, &head)
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(delta, None);
}

#[test]
fn a_conflict_committed_as_its_markers_gives_the_files_full_diff_not_a_sentence() {
    let repo = Repo::new();
    let accepted = clashing_task(&repo);
    // The worker commits the conflicted file exactly as the merge wrote it, so
    // the resolution diffs to nothing against the merge's own tree.
    let _ = std::process::Command::new("git")
        .args(["merge", "--no-edit", "main"])
        .current_dir(&repo.path)
        .output();
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "--no-edit"]);
    let head = repo.head_sha();
    let delta = beyond_conflict_resolution(&repo.path, "main", &accepted, &head)
        .unwrap_or_else(|err| panic!("{err}"))
        .unwrap_or_else(|| panic!("a delta was expected"));
    assert!(delta.contains("shared.txt"), "{delta}");
    assert!(
        delta.contains("diff --git"),
        "the reviewer gets the conflicted file's diff against the accepted commit: {delta}"
    );
    assert!(delta.contains("theirs"), "{delta}");
}
