//! The ledger-driven janitor: what it plans, and what executes out of it.

mod support;

use std::path::Path;

use shprd_core::event::{Event, EventKind, ReportStatus, ResourceAction, ResourceKind};
use shprd_core::state::RunState;
use shprd_git::archive;
use shprd_git::janitor::{self, Action};
use shprd_git::worktree;

use support::{Repo, event, integrated_run};

/// The default retention window the tests assume.
const DAYS: u32 = 30;

/// Folds `events`, panicking when the log itself is invalid.
fn fold(events: &[Event]) -> RunState {
    match RunState::fold(events) {
        Ok(state) => state,
        Err(err) => panic!("the fixture log must fold: {err}"),
    }
}

/// The events, with extra ledger entries appended.
fn with_extra(events: &[Event], kind: ResourceKind, name: &str, task: &str) -> Vec<Event> {
    let mut all = events.to_vec();
    let seq = all.len() as u64 + 1;
    let at_ms = all.last().map(|event| event.at_ms).unwrap_or(0);
    all.push(event(
        seq,
        at_ms,
        EventKind::Resource {
            action: ResourceAction::Created,
            kind,
            name: name.to_string(),
            task: Some(task.to_string()),
        },
    ));
    all
}

/// The events, with a second task added and an archive ref recorded for it.
fn archived_task(events: &[Event], task: &str, ref_name: &str) -> Vec<Event> {
    let mut all = events.to_vec();
    let mut seq = all.len() as u64 + 1;
    let at_ms = all.last().map(|event| event.at_ms).unwrap_or(0);
    all.push(event(
        seq,
        at_ms,
        EventKind::TaskAdded {
            task: task.to_string(),
            title: "the archived task".to_string(),
            scope: vec!["crates/x".to_string()],
            acceptance: vec!["it works".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        },
    ));
    seq += 1;
    all.push(event(
        seq,
        at_ms,
        EventKind::Resource {
            action: ResourceAction::Created,
            kind: ResourceKind::ArchiveRef,
            name: ref_name.to_string(),
            task: Some(task.to_string()),
        },
    ));
    all
}

/// The `at_ms` of the last event in `events`.
fn all_at(events: &[Event]) -> u64 {
    events.last().map(|event| event.at_ms).unwrap_or(0)
}

#[test]
fn never_plans_a_branch_outside_the_namespace_or_a_worktree_outside_the_root() {
    let repo = Repo::new();
    let layout = repo.layout();
    let outside = repo.path.join("outside-wt");
    let events = integrated_run("r1", "T1", "feature/x", &outside, 1_000);
    let state = fold(&events);

    let actions = janitor::plan(&state, &events, &layout, 1_000, DAYS);
    assert!(actions.is_empty(), "nothing may be planned: {actions:?}");

    let outcomes = janitor::execute(&repo.path, &layout, &actions);
    assert!(outcomes.is_empty(), "{outcomes:?}");
    repo.git(&["branch", "feature/x", "main"]);
    assert!(
        !repo.git(&["branch", "--list", "feature/x"]).is_empty(),
        "a branch shprd did not create must survive"
    );
}

#[test]
fn archives_before_deleting_and_restores_the_branch_afterwards() {
    let repo = Repo::new();
    let layout = repo.layout();
    let created = match worktree::create(&repo.path, &layout, "r1", "T1", "main") {
        Ok(created) => created,
        Err(err) => panic!("create must succeed: {err}"),
    };
    support::git_in(&created.path, &["commit", "--allow-empty", "-m", "work"]);
    let tip = support::git_in(&created.path, &["rev-parse", "HEAD"]);

    let events = integrated_run("r1", "T1", &created.branch, &created.path, 1_000);
    let state = fold(&events);
    let actions = janitor::plan(&state, &events, &layout, 2_000, DAYS);
    assert_eq!(actions.len(), 3, "{actions:?}");
    let archive_at = match actions
        .iter()
        .position(|action| matches!(action, Action::ArchiveRef { .. }))
    {
        Some(at) => at,
        None => panic!("an archive step: {actions:?}"),
    };
    let delete_at = match actions
        .iter()
        .position(|action| matches!(action, Action::DeleteBranch { .. }))
    {
        Some(at) => at,
        None => panic!("a delete step: {actions:?}"),
    };
    assert!(
        archive_at < delete_at,
        "archive must come first: {actions:?}"
    );

    let outcomes = janitor::execute(&repo.path, &layout, &actions);
    for outcome in &outcomes {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    assert!(!created.path.exists(), "the worktree must be gone");
    assert!(
        repo.git(&["branch", "--list", &created.branch]).is_empty(),
        "the branch must be gone"
    );

    let branch = match archive::restore(&repo.path, &layout, "r1", "T1") {
        Ok(branch) => branch,
        Err(err) => panic!("restore must succeed: {err}"),
    };
    assert_eq!(branch, created.branch);
    assert_eq!(repo.git(&["rev-parse", &branch]), tip, "the same commit");
}

#[test]
fn a_worktree_is_removed_without_deleting_an_unrecorded_branch() {
    let repo = Repo::new();
    let layout = repo.layout();
    let created = match worktree::create(&repo.path, &layout, "r1", "T1", "main") {
        Ok(created) => created,
        Err(err) => panic!("create must succeed: {err}"),
    };
    // The ledger knows the worktree but never recorded the branch.
    let events: Vec<Event> = integrated_run("r1", "T1", &created.branch, &created.path, 1_000)
        .into_iter()
        .filter(|event| {
            !matches!(
                &event.kind,
                EventKind::Resource {
                    action: ResourceAction::Created,
                    kind: ResourceKind::Branch,
                    ..
                }
            )
        })
        .collect();
    let state = fold(&events);
    assert!(
        !state
            .resources
            .contains_key(&(ResourceKind::Branch, created.branch.clone())),
        "the fixture must not record the branch"
    );

    let actions = janitor::plan(&state, &events, &layout, 2_000, DAYS);
    let outcomes = janitor::execute(&repo.path, &layout, &actions);
    for outcome in &outcomes {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    assert!(!created.path.exists(), "the worktree must be gone");
    assert!(
        !repo.git(&["branch", "--list", &created.branch]).is_empty(),
        "a branch the ledger never recorded must survive"
    );
}

#[test]
fn plans_nothing_while_the_task_is_still_working() {
    let repo = Repo::new();
    let layout = repo.layout();
    let created = match worktree::create(&repo.path, &layout, "r1", "T1", "main") {
        Ok(created) => created,
        Err(err) => panic!("create must succeed: {err}"),
    };
    let mut events = integrated_run("r1", "T1", &created.branch, &created.path, 1_000);
    events.truncate(5);
    let state = fold(&events);
    assert_eq!(
        state.tasks.get("T1").map(|task| task.status),
        Some(shprd_core::state::TaskStatus::Working)
    );
    let actions = janitor::plan(&state, &events, &layout, 2_000, DAYS);
    assert!(
        actions.is_empty(),
        "a working task must be left alone: {actions:?}"
    );
    assert!(created.path.exists(), "the worktree must survive");
}

#[test]
fn expires_an_archive_ref_only_after_the_retention_window() {
    let repo = Repo::new();
    let layout = repo.layout();
    let ref_name = archive::archive_ref_name("r1", "T2");
    let base = integrated_run(
        "r1",
        "T1",
        "shprd/r1/T1",
        &layout.root.join("repo/r1/T1"),
        1_000,
    );
    let events = archived_task(&base, "T2", &ref_name);
    let state = fold(&events);
    let window = u64::from(DAYS) * janitor::MILLIS_PER_DAY;

    let fresh = janitor::plan(&state, &events, &layout, 1_000 + window, DAYS);
    assert!(
        !fresh
            .iter()
            .any(|action| matches!(action, Action::ExpireArchive { .. })),
        "a ref exactly at the window must stay: {fresh:?}"
    );
    let stale = janitor::plan(&state, &events, &layout, 1_001 + window, DAYS);
    assert!(
        stale
            .iter()
            .any(|action| matches!(action, Action::ExpireArchive { .. })),
        "a ref past the window must expire: {stale:?}"
    );
}

#[test]
fn archive_age_is_measured_from_the_current_creation() {
    let repo = Repo::new();
    let layout = repo.layout();
    let ref_name = archive::archive_ref_name("r1", "T2");
    let base = integrated_run(
        "r1",
        "T1",
        "shprd/r1/T1",
        &layout.root.join("repo/r1/T1"),
        1_000,
    );
    let mut events = archived_task(&base, "T2", &ref_name);
    let mut seq = events.len() as u64 + 1;
    let at_ms = all_at(&events);
    events.push(event(
        seq,
        at_ms,
        EventKind::Resource {
            action: ResourceAction::Removed,
            kind: ResourceKind::ArchiveRef,
            name: ref_name.clone(),
            task: Some("T2".to_string()),
        },
    ));
    seq += 1;
    let recreated_ms = 9_000;
    events.push(event(
        seq,
        recreated_ms,
        EventKind::Resource {
            action: ResourceAction::Created,
            kind: ResourceKind::ArchiveRef,
            name: ref_name.clone(),
            task: Some("T2".to_string()),
        },
    ));
    let state = fold(&events);
    let window = u64::from(DAYS) * janitor::MILLIS_PER_DAY;

    let fresh = janitor::plan(&state, &events, &layout, recreated_ms + window, DAYS);
    assert!(
        !fresh
            .iter()
            .any(|action| matches!(action, Action::ExpireArchive { .. })),
        "age counts from the re-creation: {fresh:?}"
    );
    let stale = janitor::plan(&state, &events, &layout, recreated_ms + window + 1, DAYS);
    assert!(
        stale
            .iter()
            .any(|action| matches!(action, Action::ExpireArchive { .. })),
        "a re-created ref still expires: {stale:?}"
    );
}

#[test]
fn a_failed_archive_skips_its_branch_deletion_and_the_rest_still_runs() {
    let repo = Repo::new();
    let layout = repo.layout();
    let gone = "shprd/r1/GONE";
    let kept = "shprd/r1/KEPT";
    repo.git(&["branch", kept, "main"]);
    let events = integrated_run("r1", "T1", gone, &layout.root.join("repo/r1/T1"), 1_000);
    let events = with_extra(&events, ResourceKind::Branch, kept, "T1");
    let state = fold(&events);
    let actions = janitor::plan(&state, &events, &layout, 2_000, DAYS);
    assert!(actions.len() >= 4, "{actions:?}");

    let outcomes = janitor::execute(&repo.path, &layout, &actions);
    let failed_delete = outcomes
        .iter()
        .find(|outcome| matches!(&outcome.action, Action::DeleteBranch { branch, .. } if branch == gone))
        .and_then(|outcome| outcome.result.as_ref().err().cloned());
    assert!(
        failed_delete.is_some_and(|err| err.contains("skipped")),
        "{outcomes:?}"
    );
    assert!(
        repo.git(&["branch", "--list", kept]).is_empty(),
        "the other branch must still be cleaned up"
    );
}

#[test]
fn two_live_branches_for_one_task_are_archived_to_distinct_refs() {
    let repo = Repo::new();
    let layout = repo.layout();
    let second = "shprd/r1/T1-retry";
    let created = match worktree::create(&repo.path, &layout, "r1", "T1", "main") {
        Ok(created) => created,
        Err(err) => panic!("create must succeed: {err}"),
    };
    let tip = support::commit_in(&created.path, "work.txt", "work\n", "work");
    repo.git(&["branch", second, &tip]);
    let first = created.branch.as_str();
    let events = integrated_run("r1", "T1", first, &created.path, 1_000);
    let events = with_extra(&events, ResourceKind::Branch, second, "T1");
    let state = fold(&events);

    let actions = janitor::plan(&state, &events, &layout, 2_000, DAYS);
    let outcomes = janitor::execute(&repo.path, &layout, &actions);
    for outcome in &outcomes {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    for branch in [first, second] {
        assert!(
            repo.git(&["branch", "--list", branch]).is_empty(),
            "{branch} must be deleted"
        );
    }
    // The task's own branch is attempt 1's; the extra branch keeps its own name.
    let first_ref = "refs/shprd/archive/r1/T1-a1";
    let second_ref = "refs/shprd/archive/r1/T1-retry";
    assert_ne!(first_ref, second_ref);
    for ref_name in [first_ref, second_ref] {
        assert_eq!(
            repo.git(&["rev-parse", ref_name]),
            tip,
            "{ref_name} must hold the branch tip"
        );
    }
}

#[test]
fn execute_reports_the_event_for_each_step() {
    let repo = Repo::new();
    let layout = repo.layout();
    let branch = "shprd/r1/T1";
    repo.git(&["branch", branch, "main"]);
    let events = integrated_run("r1", "T1", branch, &layout.root.join("repo/r1/T1"), 1_000);
    let state = fold(&events);
    let actions: Vec<Action> = janitor::plan(&state, &events, &layout, 2_000, DAYS)
        .into_iter()
        .filter(|action| {
            matches!(
                action,
                Action::ArchiveRef { .. } | Action::DeleteBranch { .. }
            )
        })
        .collect();
    let outcomes = janitor::execute(&repo.path, &layout, &actions);
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");
    let first = match &outcomes[0].result {
        Ok(kinds) => kinds.clone(),
        Err(err) => panic!("the archive must succeed: {err}"),
    };
    assert_eq!(first.len(), 2, "the ref and the branch: {first:?}");
    match first[0].clone() {
        EventKind::Resource {
            action,
            kind,
            name,
            task,
        } => {
            assert_eq!(action, ResourceAction::Created);
            assert_eq!(kind, ResourceKind::ArchiveRef);
            assert_eq!(name, archive::archive_ref_for_attempt("r1", "T1", 1));
            assert_eq!(task.as_deref(), Some("T1"));
        }
        other => panic!("expected a resource event, got {other:?}"),
    }
    match first[1].clone() {
        EventKind::Resource {
            action,
            kind,
            name,
            task,
        } => {
            assert_eq!(action, ResourceAction::Archived);
            assert_eq!(kind, ResourceKind::Branch);
            assert_eq!(name, "shprd/r1/T1");
            assert_eq!(task.as_deref(), Some("T1"));
        }
        other => panic!("expected a resource event, got {other:?}"),
    }
}

#[test]
fn an_outside_worktree_path_is_never_executed_even_if_the_branch_is_ours() {
    let repo = Repo::new();
    let layout = repo.layout();
    let outside: &Path = &repo.path.join("outside-wt");
    let text = outside.display().to_string();
    repo.git(&["worktree", "add", "-b", "shprd/r1/OUT", &text, "main"]);
    let events = integrated_run("r1", "T1", "shprd/r1/OUT", outside, 1_000);
    let state = fold(&events);
    let actions = janitor::plan(&state, &events, &layout, 2_000, DAYS);
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, Action::RemoveWorktree { .. })),
        "the worktree must not be planned: {actions:?}"
    );
    let _ = janitor::execute(&repo.path, &layout, &actions);
    assert!(outside.is_dir(), "the worktree must survive");
}

#[test]
fn a_branch_outside_the_namespace_is_never_archived_and_a_ref_outside_it_is_refused() {
    let repo = Repo::new();
    let layout = repo.layout();
    let outside = "not-ours/T1";
    repo.git(&["branch", outside, "main"]);
    let events = integrated_run("r1", "T1", outside, &layout.root.join("repo/r1/T1"), 1_000);
    let state = fold(&events);
    let actions = janitor::plan(&state, &events, &layout, 2_000, DAYS);
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, Action::ArchiveRef { .. })),
        "a branch outside the namespace has no archive ref: {actions:?}"
    );

    // A step that names a ref outside the archive namespace writes nothing and
    // reports the refusal.
    let action = Action::ArchiveRef {
        task: "T1".to_string(),
        branch: outside.to_string(),
        ref_name: "refs/heads/kept".to_string(),
    };
    let outcomes = janitor::execute(&repo.path, &layout, &[action]);
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert!(
        outcomes[0].result.is_err(),
        "the refusal is reported, not an event: {outcomes:?}"
    );
    assert!(!repo.git(&["branch", "--list", "kept"]).contains("kept"));
}

/// The events of a run where `T1` ran twice on one branch, so both attempts
/// worked on the same branch name, and the second attempt ended as asked: landed
/// on the integration branch, or dropped by a human.
fn retried_events(worktree: &Path, dropped: bool) -> Vec<Event> {
    let branch = "shprd/r1/T1".to_string();
    let path = worktree.display().to_string();
    let task = || "T1".to_string();
    let report = |attempt: u32, status: ReportStatus| EventKind::Reported {
        task: task(),
        attempt,
        status,
        summary: "as reported".to_string(),
        tests: Vec::new(),
        checks: Vec::new(),
        changed_paths: Vec::new(),
        commit: None,
        skills_used: Vec::new(),
        proofs: Vec::new(),
    };
    let mut kinds = vec![
        EventKind::RunStarted {
            run_id: "r1".to_string(),
            repo: "/tmp/repo".to_string(),
            base_branch: "main".to_string(),
            integration_branch: "integration/m1".to_string(),
        },
        EventKind::TaskAdded {
            task: task(),
            title: "the task".to_string(),
            scope: vec!["crates/x".to_string()],
            acceptance: vec!["it works".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        },
        EventKind::Resource {
            action: ResourceAction::Created,
            kind: ResourceKind::Branch,
            name: branch.clone(),
            task: Some(task()),
        },
        EventKind::Resource {
            action: ResourceAction::Created,
            kind: ResourceKind::Worktree,
            name: path.clone(),
            task: Some(task()),
        },
        EventKind::Spawned {
            task: task(),
            attempt: 1,
            agent: "claude".to_string(),
            model: None,
            worktree: path.clone(),
            branch: branch.clone(),
        },
        report(1, ReportStatus::Failed),
        EventKind::Spawned {
            task: task(),
            attempt: 2,
            agent: "claude".to_string(),
            model: None,
            worktree: path.clone(),
            branch: branch.clone(),
        },
    ];
    if dropped {
        kinds.push(EventKind::TaskDropped {
            task: task(),
            reason: "no longer worth it".to_string(),
        });
    } else {
        kinds.push(report(2, ReportStatus::Completed));
        kinds.push(EventKind::GatePassed {
            task: task(),
            attempt: 2,
            gate: "review".to_string(),
            findings: Vec::new(),
            source: Some(shprd_core::event::ReviewSource {
                reviewer: "codex/m1".to_string(),
                findings_sha256: "ba7816bf8f01cfea".to_string(),
                request_seq: 0,
            }),
        });
        kinds.push(EventKind::Integrated {
            task: task(),
            commits: vec!["abc123".to_string()],
        });
    }
    kinds
        .into_iter()
        .enumerate()
        .map(|(index, kind)| event(index as u64 + 1, 5_000, kind))
        .collect()
}

/// Archives attempt 1, leaves attempt 2's commit on the same branch, and runs
/// the janitor over the ledger the retry left behind.
///
/// Returns the repository, the worktree path, and both attempts' commits.
fn cleanup_after_a_retry(dropped: bool) -> (Repo, std::path::PathBuf, String, String) {
    let repo = Repo::new();
    let layout = repo.layout();
    let created = match worktree::create(&repo.path, &layout, "r1", "T1", "main") {
        Ok(created) => created,
        Err(err) => panic!("create must succeed: {err}"),
    };
    // The retry archived attempt 1 under its own ref before it reused the branch.
    let first = support::commit_in(&created.path, "one.txt", "one\n", "attempt one");
    let first_ref = archive::archive_ref_for_attempt("r1", "T1", 1);
    if let Err(err) = archive::archive_to(&repo.path, &created.branch, &first_ref) {
        panic!("archiving attempt 1 must succeed: {err}");
    }
    let second = support::commit_in(&created.path, "two.txt", "two\n", "attempt two");

    let events = retried_events(&created.path, dropped);
    let events = with_extra(&events, ResourceKind::ArchiveRef, &first_ref, "T1");
    let state = fold(&events);
    let actions = janitor::plan(&state, &events, &layout, 6_000, DAYS);
    for outcome in janitor::execute(&repo.path, &layout, &actions) {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    (repo, created.path, first, second)
}

#[test]
fn a_retried_task_is_archived_under_its_final_attempts_ref_and_then_cleaned_up() {
    let (repo, path, _, second) = cleanup_after_a_retry(false);
    let final_ref = archive::archive_ref_for_attempt("r1", "T1", 2);
    assert_eq!(
        repo.git(&["rev-parse", &final_ref]),
        second,
        "attempt 2's work is kept under its own ref"
    );
    assert!(
        !path.exists(),
        "the worktree must be gone: the archive could not collide"
    );
    assert!(
        repo.git(&["branch", "--list", "shprd/r1/T1"]).is_empty(),
        "the branch must be gone once its archive exists"
    );
}

#[test]
fn a_dropped_final_attempt_is_archived_under_its_own_ref_and_cleaned_up() {
    let (repo, path, first, second) = cleanup_after_a_retry(true);
    let first_ref = archive::archive_ref_for_attempt("r1", "T1", 1);
    let final_ref = archive::archive_ref_for_attempt("r1", "T1", 2);
    assert_eq!(
        repo.git(&["rev-parse", &first_ref]),
        first,
        "attempt 1's archive is untouched"
    );
    assert_eq!(repo.git(&["rev-parse", &final_ref]), second);
    assert!(!path.exists(), "the worktree must be gone");
    assert!(
        repo.git(&["branch", "--list", "shprd/r1/T1"]).is_empty(),
        "the dropped attempt's branch must be gone, not stranded"
    );
}

/// The repo's directory name, as `worktree::create` and the janitor's scan use.
fn repo_name(repo: &Repo) -> String {
    match repo.path.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => panic!("repo path has a name"),
    }
}

fn create_in(repo: &Repo, run: &str, task: &str) -> worktree::Worktree {
    match worktree::create(&repo.path, &repo.layout(), run, task, "main") {
        Ok(created) => created,
        Err(err) => panic!("create must succeed: {err}"),
    }
}

#[test]
fn removes_a_past_run_worktree_keeps_a_dirty_one_and_never_a_branch() {
    let repo = Repo::new();
    let layout = repo.layout();
    let clean = create_in(&repo, "old", "T1");
    let dirty = create_in(&repo, "old", "T2");
    let current = create_in(&repo, "cur", "T3");
    repo.write("README.md", "x");
    support::git_in(&dirty.path, &["ls-files"]);
    // A tracked file changed in the dirty worktree.
    let tracked = support::git_in(&dirty.path, &["ls-files"]);
    let first = tracked.lines().next().unwrap_or("README.md").to_string();
    std::fs::write(dirty.path.join(&first), "changed\n").unwrap_or_else(|e| panic!("{e}"));
    // Ignored build output in the clean one does not block removal.
    let exclude = std::path::Path::new(
        &support::git_in(&clean.path, &["rev-parse", "--git-path", "info/exclude"])
            .trim()
            .to_string(),
    )
    .to_path_buf();
    let exclude = if exclude.is_absolute() {
        exclude
    } else {
        clean.path.join(exclude)
    };
    if let Some(dir) = exclude.parent() {
        std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
    }
    std::fs::write(&exclude, "junk.txt\n").unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(clean.path.join("junk.txt"), "x").unwrap_or_else(|e| panic!("{e}"));
    // A brand-new untracked file is uncommitted work: the worktree is kept.
    let fresh = create_in(&repo, "old", "T4");
    std::fs::write(fresh.path.join("new.txt"), "work").unwrap_or_else(|e| panic!("{e}"));

    let events = integrated_run("cur", "T3", &current.branch, &current.path, 1_000);
    let state = fold(&events);
    let actions = janitor::scan(&repo.path, &layout, &repo_name(&repo), &state, false);
    assert!(
        actions.contains(&Action::RemovePastWorktree {
            path: clean.path.clone()
        }),
        "{actions:?}"
    );
    assert!(
        actions.contains(&Action::KeepDirtyWorktree {
            path: dirty.path.clone()
        }),
        "{actions:?}"
    );
    assert!(
        actions.contains(&Action::KeepDirtyWorktree {
            path: fresh.path.clone()
        }),
        "{actions:?}"
    );
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, Action::RemovePastWorktree { path } if *path == current.path)),
        "the current run is never a past run: {actions:?}"
    );

    for outcome in janitor::execute(&repo.path, &layout, &actions) {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    assert!(!clean.path.exists());
    assert!(dirty.path.exists(), "a dirty worktree is never removed");
    assert!(
        fresh.path.join("new.txt").exists(),
        "untracked work survives"
    );
    assert!(current.path.exists());
    assert!(
        !repo.git(&["branch", "--list", &clean.branch]).is_empty(),
        "the branch stays"
    );
}

#[test]
fn removes_target_of_a_handed_in_task_and_reports_the_size() {
    let repo = Repo::new();
    let layout = repo.layout();
    let created = create_in(&repo, "cur", "T1");
    let target = created.path.join("target");
    std::fs::create_dir_all(target.join("debug")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(target.join("CACHEDIR.TAG"), b"").unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(target.join("debug/out"), vec![0u8; 2048]).unwrap_or_else(|e| panic!("{e}"));

    let events = integrated_run("cur", "T1", &created.branch, &created.path, 1_000);
    let state = fold(&events);
    let actions = janitor::scan(&repo.path, &layout, &repo_name(&repo), &state, false);
    assert_eq!(actions.len(), 1, "{actions:?}");
    assert!(actions[0].describe().contains("2.0 KB"), "{actions:?}");

    let outcomes = janitor::execute(&repo.path, &layout, &actions);
    assert_eq!(janitor::freed_bytes(&outcomes), 2048);
    assert!(!target.exists());
    assert!(created.path.exists(), "only target/ goes");
    assert!(janitor::scan(&repo.path, &layout, &repo_name(&repo), &state, false).is_empty());
}

/// Build output of a task that only reported is left alone: its reviewer, or a
/// reopened worker, may be compiling in that very worktree, and removing it
/// mid-build is what the next cargo run then rebuilds from nothing.
#[test]
fn keeps_the_build_output_of_a_task_that_only_reported() {
    let repo = Repo::new();
    let layout = repo.layout();
    let created = create_in(&repo, "cur", "T1");
    let target = created.path.join("target");
    std::fs::create_dir_all(&target).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(target.join("out"), vec![0u8; 64]).unwrap_or_else(|e| panic!("{e}"));

    // The run stops at the hand-in (its review passed): not Integrated.
    let mut events = integrated_run("cur", "T1", &created.branch, &created.path, 1_000);
    events.retain(|e| !matches!(e.kind, EventKind::Integrated { .. }));
    let state = fold(&events);
    assert_eq!(
        state.tasks["T1"].status,
        shprd_core::state::TaskStatus::Passed
    );
    let actions = janitor::scan(&repo.path, &layout, &repo_name(&repo), &state, false);
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, Action::RemoveBuildOutput { .. })),
        "{actions:?}"
    );
    assert!(target.exists());
}

/// With `free_on_pass`, a task whose review passed gives its build output back;
/// the code stays, and a task that only reported keeps it either way.
#[test]
fn frees_the_build_output_of_a_passed_task_when_asked() {
    let repo = Repo::new();
    let layout = repo.layout();
    let created = create_in(&repo, "cur", "T1");
    let target = created.path.join("target");
    std::fs::create_dir_all(&target).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(target.join("CACHEDIR.TAG"), b"").unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(target.join("out"), vec![0u8; 64]).unwrap_or_else(|e| panic!("{e}"));

    let mut events = integrated_run("cur", "T1", &created.branch, &created.path, 1_000);
    events.retain(|e| !matches!(e.kind, EventKind::Integrated { .. }));
    let state = fold(&events);
    assert_eq!(
        state.tasks["T1"].status,
        shprd_core::state::TaskStatus::Passed
    );
    let name = repo_name(&repo);
    assert!(janitor::scan(&repo.path, &layout, &name, &state, false).is_empty());

    let actions = janitor::scan(&repo.path, &layout, &name, &state, true);
    assert_eq!(actions.len(), 1, "{actions:?}");
    for outcome in janitor::execute(&repo.path, &layout, &actions) {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    assert!(!target.exists());
    assert!(created.path.exists(), "only target/ goes");
}

#[test]
fn removes_a_worktree_directly_under_the_repo_root_and_finds_unrecorded_target() {
    let repo = Repo::new();
    let layout = repo.layout();
    let flat = layout.root.join(repo_name(&repo)).join("m11-close");
    if let Some(parent) = flat.parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
    }
    let flat_str = flat.to_string_lossy().into_owned();
    repo.git(&["worktree", "add", "--detach", &flat_str, "main"]);
    let current = create_in(&repo, "cur", "T3");
    let target = current.path.join("target");
    std::fs::create_dir_all(&target).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(target.join("CACHEDIR.TAG"), b"").unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(target.join("out"), vec![0u8; 512]).unwrap_or_else(|e| panic!("{e}"));

    // The ledger holds the run and task but no worktree resource: found on disk.
    let mut events = integrated_run("cur", "T3", &current.branch, &current.path, 1_000);
    events.retain(|e| !matches!(e.kind, EventKind::Resource { .. }));
    let state = fold(&events);
    let actions = janitor::scan(&repo.path, &layout, &repo_name(&repo), &state, false);
    assert!(
        actions.contains(&Action::RemovePastWorktree { path: flat.clone() }),
        "{actions:?}"
    );
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, Action::RemoveBuildOutput { path, .. } if *path == target)),
        "{actions:?}"
    );
    for outcome in janitor::execute(&repo.path, &layout, &actions) {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    assert!(!flat.exists());
    assert!(!target.exists());
}

/// Makes a tracked file in `path` differ from its commit.
fn dirty_tracked(path: &Path) {
    std::fs::write(path.join("tracked.txt"), "committed\n").unwrap_or_else(|e| panic!("{e}"));
    for args in [&["add", "tracked.txt"][..], &["commit", "-m", "track"][..]] {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(path)
            .output()
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(out.status.success(), "{out:?}");
    }
    std::fs::write(path.join("tracked.txt"), "edited, never committed\n")
        .unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn a_worktree_with_a_tracked_edit_is_kept_unless_the_task_landed_with_a_merge() {
    let repo = Repo::new();
    let layout = repo.layout();
    let kept = create_in(&repo, "r1", "T1");
    dirty_tracked(&kept.path);
    let spent = create_in(&repo, "r1", "T2");
    dirty_tracked(&spent.path);

    let actions = vec![
        Action::RemoveWorktree {
            task: "T1".into(),
            path: kept.path.clone(),
            spent: false,
        },
        Action::DeleteBranch {
            task: "T1".into(),
            branch: kept.branch.clone(),
        },
        Action::RemoveWorktree {
            task: "T2".into(),
            path: spent.path.clone(),
            spent: true,
        },
    ];
    let outcomes = janitor::execute(&repo.path, &layout, &actions);
    assert!(
        outcomes[0]
            .result
            .as_ref()
            .is_err_and(|e| e.contains("uncommitted")),
        "{outcomes:?}"
    );
    assert!(
        outcomes[1].result.is_err(),
        "its branch stays: {outcomes:?}"
    );
    assert!(
        outcomes[0].kept && outcomes[1].kept,
        "a deliberate keep is not a failure: {outcomes:?}"
    );
    assert!(!outcomes[2].kept, "{outcomes:?}");
    assert!(outcomes[2].result.is_ok(), "{outcomes:?}");
    assert!(kept.path.join("tracked.txt").exists());
    assert!(!spent.path.exists());
}

#[test]
fn a_build_folder_without_a_cache_tag_is_not_build_output() {
    let repo = Repo::new();
    let layout = repo.layout();
    let created = create_in(&repo, "cur", "T1");
    let target = created.path.join("target");
    std::fs::create_dir_all(&target).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(target.join("source.rs"), "fn main() {}").unwrap_or_else(|e| panic!("{e}"));
    let events = integrated_run("cur", "T1", &created.branch, &created.path, 1_000);
    let state = fold(&events);
    assert!(janitor::scan(&repo.path, &layout, &repo_name(&repo), &state, false).is_empty());
}

/// A worktree whose `.git` git cannot use, with untracked work inside.
fn break_git(repo: &Repo, task: &str, how: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let created = create_in(repo, "cur", task);
    std::fs::write(created.path.join("notes.txt"), "only copy\n").unwrap_or_else(|e| panic!("{e}"));
    let dot_git = created.path.join(".git");
    match how {
        "missing" => std::fs::remove_file(&dot_git).unwrap_or_else(|e| panic!("{e}")),
        "dangling" => std::fs::write(&dot_git, "gitdir: /private/tmp/shprd-no-such-admin\n")
            .unwrap_or_else(|e| panic!("{e}")),
        _ => std::fs::set_permissions(&dot_git, std::fs::Permissions::from_mode(0o000))
            .unwrap_or_else(|e| panic!("{e}")),
    }
    created.path
}

#[test]
fn a_folder_git_cannot_inspect_is_kept_missing_unreadable_or_dangling_gitfile() {
    for how in ["missing", "unreadable", "dangling"] {
        let repo = Repo::new();
        let layout = repo.layout();
        let past = break_git(&repo, "T1", how);
        let current = break_git(&repo, "T2", how);
        let actions = vec![
            Action::RemovePastWorktree { path: past.clone() },
            Action::RemoveWorktree {
                task: "T2".into(),
                path: current.clone(),
                spent: true,
            },
        ];
        let outcomes = janitor::execute(&repo.path, &layout, &actions);
        for outcome in &outcomes {
            assert!(outcome.result.is_err(), "{how}: {outcome:?}");
        }
        assert!(past.join("notes.txt").exists(), "{how}: past kept");
        assert!(current.join("notes.txt").exists(), "{how}: current kept");
    }
}

/// Pushes one ledger event onto `events`.
fn push_resource(
    events: &[Event],
    action: ResourceAction,
    kind: ResourceKind,
    name: &str,
) -> Vec<Event> {
    let mut all = events.to_vec();
    let seq = all.len() as u64 + 1;
    let at_ms = all.last().map(|event| event.at_ms).unwrap_or(0);
    all.push(event(
        seq,
        at_ms,
        EventKind::Resource {
            action,
            kind,
            name: name.to_string(),
            task: Some("T1".to_string()),
        },
    ));
    all
}

#[test]
fn an_archived_branch_is_deleted_once_its_worktree_is_gone() {
    let repo = Repo::new();
    let layout = repo.layout();
    let wt = repo.path.join("wt-gone");
    let events = integrated_run("r1", "T1", "shprd/r1/T1", &wt, 1_000);
    // First pass: the archive is done and the worktree was kept.
    let archived = push_resource(
        &events,
        ResourceAction::Archived,
        ResourceKind::Branch,
        "shprd/r1/T1",
    );
    let held = janitor::plan(&fold(&archived), &archived, &layout, 2_000, DAYS);
    assert!(
        !held
            .iter()
            .any(|a| matches!(a, Action::DeleteBranch { .. } | Action::ArchiveRef { .. })),
        "a live worktree still holds the branch: {held:?}"
    );
    // The worktree is gone: the branch is archived again, then deleted, so a
    // commit made after the first archive is not lost with it.
    let gone = push_resource(
        &archived,
        ResourceAction::Removed,
        ResourceKind::Worktree,
        &wt.display().to_string(),
    );
    let actions = janitor::plan(&fold(&gone), &gone, &layout, 2_000, DAYS);
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, Action::DeleteBranch { branch, .. } if branch == "shprd/r1/T1")),
        "{actions:?}"
    );
    let archive_at = actions
        .iter()
        .position(|a| matches!(a, Action::ArchiveRef { branch, .. } if branch == "shprd/r1/T1"));
    let delete_at = actions
        .iter()
        .position(|a| matches!(a, Action::DeleteBranch { .. }));
    assert!(
        archive_at.is_some() && archive_at < delete_at,
        "archive first: {actions:?}"
    );
}

#[test]
fn a_commit_made_after_the_first_archive_survives_the_branch_deletion() {
    let repo = Repo::new();
    let layout = repo.layout();
    let wt = repo.path.join("wt-gone");
    let branch = "shprd/r1/T1";
    repo.git(&["branch", branch, "main"]);
    let events = integrated_run("r1", "T1", branch, &wt, 1_000);
    // The first archive happened, then the worktree was removed.
    let Ok(first) = archive::archive_attempt(
        &repo.path,
        branch,
        &archive::archive_ref_for_attempt("r1", "T1", 1),
    ) else {
        panic!("the first archive must succeed");
    };
    let mut state_events = push_resource(
        &events,
        ResourceAction::Archived,
        ResourceKind::Branch,
        branch,
    );
    state_events = push_resource(
        &state_events,
        ResourceAction::Removed,
        ResourceKind::Worktree,
        &wt.display().to_string(),
    );
    // The rescue: a commit on the branch after the archive.
    repo.git(&["checkout", "-q", branch]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", "rescued work"]);
    repo.git(&["checkout", "-q", "main"]);
    let tip = repo.git(&["rev-parse", branch]).trim().to_string();
    assert_ne!(tip, first.sha);
    let actions = janitor::plan(&fold(&state_events), &state_events, &layout, 2_000, DAYS);
    let outcomes = janitor::execute(&repo.path, &layout, &actions);
    assert!(outcomes.iter().all(|o| o.result.is_ok()), "{outcomes:?}");
    assert!(repo.git(&["branch", "--list", branch]).trim().is_empty());
    let kept = repo.git(&["rev-parse", &first.ref_name]).trim().to_string();
    assert_eq!(kept, tip, "the archive ref holds the rescued commit");
    // The events the outcomes record are all accepted by the rules.
    let mut all = state_events.clone();
    for outcome in &outcomes {
        for kind in outcome.result.iter().flatten() {
            let seq = all.len() as u64 + 1;
            all.push(event(seq, 2_000, kind.clone()));
        }
    }
    let _ = fold(&all);
}

/// Makes one run's shared build cache folder holding `bytes` bytes.
fn make_cache(layout: &shprd_git::worktree::Layout, repo: &Repo, run: &str, bytes: usize) {
    let dir =
        shprd_git::build_cache::run_dir(layout, &repo_name(repo), run).join("cargo_target_dir");
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(dir.join("out"), vec![0u8; bytes]).unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn a_past_runs_shared_build_cache_goes_and_the_open_runs_stays() {
    let repo = Repo::new();
    let layout = repo.layout();
    let current = create_in(&repo, "cur", "T1");
    make_cache(&layout, &repo, "old", 4096);
    make_cache(&layout, &repo, "cur", 1024);

    let events = integrated_run("cur", "T1", &current.branch, &current.path, 1_000);
    let state = fold(&events);
    let actions = janitor::scan(&repo.path, &layout, &repo_name(&repo), &state, false);
    let removed: Vec<&str> = actions
        .iter()
        .filter_map(|a| match a {
            Action::RemoveBuildCache { run, .. } => Some(run.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(removed, vec!["old"], "{actions:?}");

    let outcomes = janitor::execute(&repo.path, &layout, &actions);
    assert!(janitor::freed_bytes(&outcomes) >= 4096);
    let old = shprd_git::build_cache::run_dir(&layout, &repo_name(&repo), "old");
    let cur = shprd_git::build_cache::run_dir(&layout, &repo_name(&repo), "cur");
    assert!(!old.exists());
    assert!(
        cur.exists(),
        "the open run's cache is not a plain cleanup's"
    );
}

#[test]
fn under_the_disk_floor_the_open_runs_cache_goes_unless_a_task_is_building() {
    let repo = Repo::new();
    let layout = repo.layout();
    let current = create_in(&repo, "cur", "T1");
    make_cache(&layout, &repo, "cur", 1024);
    let name = repo_name(&repo);

    // A task that is still working keeps the cache: removing a build folder
    // under a running build fails that build.
    let mut events = integrated_run("cur", "T1", &current.branch, &current.path, 1_000);
    events.retain(|e| {
        !matches!(
            e.kind,
            EventKind::Reported { .. }
                | EventKind::GatePassed { .. }
                | EventKind::Integrated { .. }
        )
    });
    let working = fold(&events);
    assert_eq!(
        working.tasks["T1"].status,
        shprd_core::state::TaskStatus::Working
    );
    assert!(janitor::plan_build_cache(&layout, &name, &working, true).is_empty());

    let events = integrated_run("cur", "T1", &current.branch, &current.path, 1_000);
    let idle = fold(&events);
    assert!(janitor::plan_build_cache(&layout, &name, &idle, false).is_empty());
    let actions = janitor::plan_build_cache(&layout, &name, &idle, true);
    assert_eq!(actions.len(), 1, "{actions:?}");
    for outcome in janitor::execute(&repo.path, &layout, &actions) {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    assert!(!shprd_git::build_cache::run_dir(&layout, &name, "cur").exists());
}

#[test]
fn a_build_cache_removal_outside_the_worktree_root_is_refused() {
    let repo = Repo::new();
    let layout = repo.layout();
    let outside = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(outside.path().join("keep"), b"x").unwrap_or_else(|e| panic!("{e}"));
    let action = Action::RemoveBuildCache {
        run: "x".to_string(),
        path: outside.path().to_path_buf(),
        bytes: 1,
    };
    let outcomes = janitor::execute(&repo.path, &layout, &[action]);
    assert!(outcomes[0].result.is_ok());
    assert!(outside.path().join("keep").exists());
}

/// A reviewer's copy of the code (with a build) goes once its task landed; the
/// packet's findings stay, and a review still in progress is never touched.
#[test]
fn removes_the_review_copy_of_a_landed_task_but_not_an_in_progress_one() {
    let repo = Repo::new();
    let layout = repo.layout();
    let created = create_in(&repo, "cur", "T1");
    let events = integrated_run("cur", "T1", &created.branch, &created.path, 1_000);
    let mut events = archived_task(&events, "T2", "refs/shprd/archive/x");
    // T2 was added but never landed: its review is still in progress.
    events.truncate(events.len().saturating_sub(1));
    let state = fold(&events);
    let reviews = janitor::review_packets_dir(&layout, "cur")
        .unwrap_or_else(|| panic!("the run id is plain"));
    let make = |packet: &str| {
        let copy = reviews.join(packet).join("worktree");
        std::fs::create_dir_all(copy.join("target")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(copy.join("target/big"), vec![0u8; 512]).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(reviews.join(packet).join("findings.json"), "[]")
            .unwrap_or_else(|e| panic!("{e}"));
        copy
    };
    let landed = make("T1-a1");
    let running = make("T2-a1");

    let actions = janitor::scan(&repo.path, &layout, &repo_name(&repo), &state, false);
    assert!(
        actions.iter().any(
            |a| matches!(a, Action::RemoveReviewCopy { path, bytes, .. } if *path == landed && *bytes >= 512)
        ),
        "{actions:?}"
    );
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, Action::RemoveReviewCopy { path, .. } if *path == running)),
        "{actions:?}"
    );
    for outcome in janitor::execute(&repo.path, &layout, &actions) {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    assert!(!landed.exists());
    assert!(
        reviews.join("T1-a1/findings.json").is_file(),
        "packet stays"
    );
    assert!(
        running.join("target/big").is_file(),
        "in-progress untouched"
    );
}

/// Folders of closed and unknown runs are swept; a live run's, the build seed's
/// and a dotted folder's never; an empty run folder goes.
#[test]
fn sweeps_folders_of_closed_and_unknown_runs_but_never_a_live_one() {
    use std::time::Duration;
    let repo = Repo::new();
    let layout = repo.layout().for_repo(&repo.path);
    let name = repo_name(&repo);
    let created = create_in(&repo, "live", "T1");
    let events = integrated_run("live", "T1", &created.branch, &created.path, 1_000);
    let mut state = fold(&events);
    state.finished = false;
    let tasks = layout.root.join(&name);
    let reviews = layout.reviews_root();
    let put = |dir: &Path| {
        std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.join("f"), vec![0u8; 64]).unwrap_or_else(|e| panic!("{e}"));
    };
    // Task copies and review folders of a closed run, an unknown run and the live run.
    for run in ["closed1", "unknown1", "live"] {
        put(&tasks.join(run).join("T9"));
        put(&reviews.join(run).join("T9-a1").join("proof"));
    }
    put(&tasks.join(".build-seed").join("debug"));
    put(&tasks.join(".build-cache").join("x"));
    std::fs::create_dir_all(tasks.join("emptyrun")).unwrap_or_else(|e| panic!("{e}"));
    let mut known = janitor::KnownRuns {
        closed: ["closed1".to_string()].into(),
        complete: true,
    };
    let actions = janitor::plan_stale_folders(&layout, &name, &state, &known, &[], Duration::ZERO);
    let planned = |path: &Path| {
        actions
            .iter()
            .any(|a| matches!(a, Action::RemoveStaleFolder { path: p, .. } if p == path))
    };
    assert!(planned(&tasks.join("closed1").join("T9")), "{actions:?}");
    assert!(planned(&tasks.join("unknown1").join("T9")), "{actions:?}");
    assert!(planned(&reviews.join("closed1")), "{actions:?}");
    assert!(planned(&reviews.join("unknown1")), "{actions:?}");
    assert!(planned(&tasks.join("emptyrun")), "{actions:?}");
    for kept in [
        tasks.join("live"),
        tasks.join("live").join("T9"),
        reviews.join("live"),
        tasks.join(".build-seed"),
        tasks.join(".build-seed").join("debug"),
        tasks.join(".build-cache"),
    ] {
        assert!(!planned(&kept), "{kept:?} must stay: {actions:?}");
    }
    // A recent unknown folder waits out the grace; a run whose logs could not
    // all be read is never called unknown.
    let fresh = janitor::plan_stale_folders(
        &layout,
        &name,
        &state,
        &known,
        &[],
        Duration::from_secs(3600),
    );
    assert!(
        !fresh
            .iter()
            .any(|a| matches!(a, Action::RemoveStaleFolder { run, .. } if run == "unknown1")),
        "{fresh:?}"
    );
    known.complete = false;
    let partial = janitor::plan_stale_folders(&layout, &name, &state, &known, &[], Duration::ZERO);
    assert!(
        !partial
            .iter()
            .any(|a| matches!(a, Action::RemoveStaleFolder { run, .. } if run == "unknown1")),
        "{partial:?}"
    );
    // Executing removes them, and the run folder with its last copy.
    for outcome in janitor::execute(&repo.path, &layout, &actions) {
        assert!(outcome.result.is_ok(), "{outcome:?}");
    }
    assert!(!tasks.join("closed1").exists());
    assert!(!tasks.join("unknown1").exists());
    assert!(!tasks.join("emptyrun").exists());
    assert!(!reviews.join("closed1").exists());
    assert!(!reviews.join("unknown1").exists());
    assert!(tasks.join("live").join("T9").join("f").is_file());
    assert!(
        reviews
            .join("live")
            .join("T9-a1")
            .join("proof")
            .join("f")
            .is_file()
    );
    assert!(tasks.join(".build-seed").join("debug").join("f").is_file());
}

/// A task copy that is a git worktree with an uncommitted change is kept.
#[test]
fn a_dirty_task_copy_of_a_closed_run_is_kept() {
    let repo = Repo::new();
    let layout = repo.layout().for_repo(&repo.path);
    let name = repo_name(&repo);
    let dirty = layout.root.join(&name).join("closed1").join("T1");
    std::fs::create_dir_all(dirty.parent().unwrap_or_else(|| panic!("parent")))
        .unwrap_or_else(|e| panic!("{e}"));
    let text = dirty.to_string_lossy().into_owned();
    repo.git(&["worktree", "add", "-b", "shprd/closed1/T1", &text, "main"]);
    std::fs::write(dirty.join("new.txt"), "work").unwrap_or_else(|e| panic!("{e}"));
    let action = Action::RemoveStaleFolder {
        run: "closed1".into(),
        path: dirty.clone(),
        bytes: 0,
        kind: janitor::StaleKind::TaskCopy,
    };
    let outcomes = janitor::execute(&repo.path, &layout, &[action]);
    assert!(outcomes[0].result.is_err(), "{outcomes:?}");
    assert!(
        outcomes[0].kept,
        "a kept copy is not a failure: {outcomes:?}"
    );
    assert!(dirty.join("new.txt").is_file());
}

/// A write deep in an unknown run's folder keeps it live, though the folders
/// above the file keep their old modification time.
#[test]
fn a_deep_recent_write_keeps_an_unknown_run_folder() {
    use std::time::Duration;
    let repo = Repo::new();
    let layout = repo.layout().for_repo(&repo.path);
    let name = repo_name(&repo);
    let state = fold(&[]);
    let known = janitor::KnownRuns {
        closed: Default::default(),
        complete: true,
    };
    let deep = layout
        .root
        .join(&name)
        .join("unknown2")
        .join("T1")
        .join("src");
    std::fs::create_dir_all(&deep).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(deep.join("main.rs"), "fn main() {}").unwrap_or_else(|e| panic!("{e}"));
    let planned = janitor::plan_stale_folders(
        &layout,
        &name,
        &state,
        &known,
        &[],
        Duration::from_secs(3600),
    );
    assert!(planned.is_empty(), "{planned:?}");
}

/// Archiving a finished run's review packets drops the proof copies too.
#[test]
fn archiving_review_packets_drops_the_proof_copies() {
    let repo = Repo::new();
    let layout = repo.layout().for_repo(&repo.path);
    let dir = janitor::review_packets_dir(&layout, "r7").unwrap_or_else(|| panic!("plain id"));
    let packet = dir.join("T1-a1");
    std::fs::create_dir_all(packet.join("proof")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(packet.join("proof/0-shot.png"), vec![0u8; 256])
        .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(packet.join("findings.json"), "[]").unwrap_or_else(|e| panic!("{e}"));
    let action = Action::ArchiveReviewPackets {
        run: "r7".into(),
        dir: dir.clone(),
    };
    let outcomes = janitor::execute(&repo.path, &layout, &[action]);
    assert!(outcomes[0].result.is_ok(), "{outcomes:?}");
    let archived = janitor::review_archive_dir(&layout, "r7").unwrap_or_else(|| panic!("id"));
    assert!(archived.join("T1-a1/findings.json").is_file());
    assert!(!archived.join("T1-a1/proof").exists());
}
