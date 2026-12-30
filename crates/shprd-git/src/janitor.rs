//! The local janitor: what shprd may clean up, decided from its own ledger.
//!
//! Nothing here looks at the repository to decide what to delete. The plan is
//! pure — folded state plus the event log in, a list of [`Action`]s out — and
//! only names that are already in the ledger *and* inside shprd's namespace and
//! worktree root are ever planned. Archiving always precedes the branch
//! deletion that follows it, so a deleted branch stays recoverable, and a
//! worktree removal never deletes a branch: only a `Live` `Branch` resource
//! earns a [`Action::DeleteBranch`]. The one remote shprd touches is `origin`,
//! and only to delete a `Live` `RemoteBranch` that the merged pull request names
//! as its head.
//!
//! A finished run's review packet folder, `<home>/.shprd/reviews/<run>`, is
//! cleaned up the same way: copied aside first and deleted only once that copy
//! succeeded. It is shprd's own directory rather than a git object, and its
//! path is derived from the layout and the run id alone, so the plan — not the
//! ledger — is what proves it may go. The removal is still recorded, because a
//! cleanup the log cannot show is a cleanup nobody can audit: nothing may be
//! created once the run has finished, so a folder no earlier record held is
//! closed by a removal the ledger accepts without a prior creation.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use shprd_core::event::{Event, EventKind, ResourceAction, ResourceKind, TaskId};
use shprd_core::state::{ResourceStatus, RunState, Task, TaskStatus};

use crate::archive;
use crate::git::Git;
use crate::worktree::{self, Layout};

/// Milliseconds in a day, for the archive-expiry arithmetic.
pub const MILLIS_PER_DAY: u64 = 86_400_000;

/// The name the janitor groups the run's integration resources under.
///
/// They are not a task's: shprd records them with no task at all. This is the
/// layout segment that names the integration worktree's directory, and no real
/// task id starts with `_`, so the two cannot collide.
const INTEGRATION_TASK: &str = "_int";

/// Marks the error of a task copy the sweep kept on purpose.
const STALE_KEPT: &str = "kept";

/// What a [`Action::RemoveStaleFolder`] removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleKind {
    /// `<worktree root>/<repo>/<run>/<task>`: a task's copy of the code.
    TaskCopy,
    /// `<reviews>/<run>`: a run's review packets, archived then deleted.
    ReviewPackets,
    /// A run folder with nothing in it.
    Empty,
}

/// One step the janitor would take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Point the branch's archive ref at its tip.
    ///
    /// The ref is named by the plan, never derived here: a task's branch is
    /// archived under its attempt's own ref, so the branch a retry reused and
    /// the janitor's cleanup of it can never offer one ref two commits.
    ArchiveRef {
        /// The task.
        task: TaskId,
        /// The branch to archive.
        branch: String,
        /// The archive ref to write, from [`archive::archive_ref_for_attempt`]
        /// for a task's branch or [`archive::archive_ref_for_branch`] for one
        /// that is not a task's.
        ref_name: String,
    },
    /// Remove a worktree shprd created, keeping its branch.
    ///
    /// The branch is not deleted here: it may be one the ledger never recorded
    /// creating. A recorded branch goes through [`Action::DeleteBranch`].
    RemoveWorktree {
        /// The task it was created for.
        task: TaskId,
        /// Where it lives.
        path: PathBuf,
        /// True when nothing in the worktree can be needed again: the task
        /// landed with a merge, or the worktree is the run's integration one.
        /// Any other worktree keeps a tracked uncommitted change: the removal
        /// is refused rather than forced, because the archive ref holds
        /// commits only.
        spent: bool,
    },
    /// Delete a local branch shprd created, after it was archived.
    DeleteBranch {
        /// The task it was created for.
        task: TaskId,
        /// The branch.
        branch: String,
    },
    /// Delete an archive ref whose age has passed the retention window.
    ExpireArchive {
        /// The task it holds history for.
        task: TaskId,
        /// The ref.
        ref_name: String,
    },
    /// Delete a branch on `origin` that was pushed for a merged pull request.
    ///
    /// This is the only action that talks to a remote, and it is only ever
    /// planned for a branch the ledger recorded `Live` *and* that the merged
    /// pull request names as its head — so shprd deletes a remote branch only
    /// when the forge has already taken its commits.
    DeleteRemoteBranch {
        /// The branch, as it is named on the remote.
        branch: String,
    },
    /// Archive a finished run's review packet folder, then delete it.
    ///
    /// The folder is `<home>/.shprd/reviews/<run>`. It is copied to
    /// [`review_archive_dir`] first and removed only once that copy succeeded,
    /// so a failed archive never loses a packet. The path is derived from the
    /// layout and run id, so it is always shprd's own directory — which is why
    /// a finished run's folder is cleaned whether or not an earlier record ever
    /// held it. The removal is what the ledger records.
    ArchiveReviewPackets {
        /// The run the packets belong to.
        run: String,
        /// The folder holding them.
        dir: PathBuf,
    },
    /// Remove a worktree of a past run, found on disk under the worktree root.
    ///
    /// Only a worktree with no uncommitted tracked change is planned this way;
    /// the branch and its archive refs are never touched.
    RemovePastWorktree {
        /// The worktree.
        path: PathBuf,
    },
    /// A past run's worktree holding an uncommitted tracked change: listed, never
    /// removed.
    KeepDirtyWorktree {
        /// The worktree.
        path: PathBuf,
    },
    /// Remove a reviewer's disposable copy of the code, `<packet>/worktree`, of a
    /// task that landed or was dropped.
    ///
    /// Only the copy goes: the packet's findings, contract and proof stay for
    /// the run's pull request and the review gate until the run ends.
    RemoveReviewCopy {
        /// The task.
        task: TaskId,
        /// The copy, `<reviews>/<run>/<task>-a<N>/worktree`.
        path: PathBuf,
        /// Its size in bytes when it was planned.
        bytes: u64,
    },
    /// Remove a folder of a run that is closed or that no log names, found on
    /// disk: a task copy, a review folder, or an empty run folder.
    ///
    /// Never planned for the open run, a dotted folder (the build seed and cache)
    /// or a link. The branches and archive refs are not touched.
    RemoveStaleFolder {
        /// The run folder's name.
        run: String,
        /// The folder.
        path: PathBuf,
        /// Its size in bytes when it was planned.
        bytes: u64,
        /// What the folder is.
        kind: StaleKind,
    },
    /// Remove the `target/` build output of a task whose attempt has handed in.
    RemoveBuildOutput {
        /// The task.
        task: TaskId,
        /// The `target` directory.
        path: PathBuf,
        /// Its size in bytes when it was planned.
        bytes: u64,
    },
    /// Remove a run's shared build cache (`tasks.build_cache`).
    RemoveBuildCache {
        /// The run the cache belongs to.
        run: String,
        /// Its folder under the worktree root.
        path: PathBuf,
        /// Its size in bytes when it was planned.
        bytes: u64,
    },
}

impl Action {
    /// A one-line, human-readable description of the step.
    pub fn describe(&self) -> String {
        match self {
            Self::ArchiveRef {
                task,
                branch,
                ref_name,
            } => format!("archive {task}: {branch} -> {ref_name}"),
            Self::RemoveWorktree { task, path, .. } => {
                format!("remove worktree {task}: {}", path.display())
            }
            Self::DeleteBranch { task, branch } => format!("delete branch {task}: {branch}"),
            Self::ExpireArchive { task, ref_name } => {
                format!("expire archive {task}: {ref_name}")
            }
            Self::DeleteRemoteBranch { branch } => format!("delete remote branch {branch}"),
            Self::ArchiveReviewPackets { run, dir, .. } => {
                format!("archive review packets {run}: {}", dir.display())
            }
            Self::RemovePastWorktree { path } => {
                format!("remove past-run worktree: {}", path.display())
            }
            Self::KeepDirtyWorktree { path } => {
                format!(
                    "keep past-run worktree (uncommitted change): {}",
                    path.display()
                )
            }
            Self::RemoveReviewCopy { task, path, bytes } => {
                format!(
                    "remove review copy {task}: {} ({})",
                    path.display(),
                    human_size(*bytes)
                )
            }
            Self::RemoveStaleFolder {
                run, path, bytes, ..
            } => {
                format!(
                    "remove folder of closed or unknown run {run}: {} ({})",
                    path.display(),
                    human_size(*bytes)
                )
            }
            Self::RemoveBuildOutput { task, path, bytes } => {
                format!(
                    "remove build output {task}: {} ({})",
                    path.display(),
                    human_size(*bytes)
                )
            }
            Self::RemoveBuildCache { run, path, bytes } => {
                format!(
                    "remove shared build cache of run {run}: {} ({})",
                    path.display(),
                    human_size(*bytes)
                )
            }
        }
    }

    /// The ledger events this step appends when it succeeds, in order.
    ///
    /// Archiving records two: the branch's archive ref now exists, and the
    /// branch is archived — kept, but out of service. Both names come from the
    /// step itself, so the event records exactly the ref the archive wrote.
    ///
    /// A review packet folder's step records its removal, whether or not the
    /// ledger ever held the folder: the folder is shprd's own by construction,
    /// and `execute` only yields these events for a folder it actually removed,
    /// so a second apply with nothing left records nothing.
    pub fn events(&self) -> Vec<EventKind> {
        match self {
            Self::ArchiveRef {
                task,
                branch,
                ref_name,
            } => vec![
                EventKind::Resource {
                    action: ResourceAction::Created,
                    kind: ResourceKind::ArchiveRef,
                    name: ref_name.clone(),
                    task: recorded_task(task),
                },
                EventKind::Resource {
                    action: ResourceAction::Archived,
                    kind: ResourceKind::Branch,
                    name: branch.clone(),
                    task: recorded_task(task),
                },
            ],
            Self::RemoveWorktree { task, path, .. } => vec![EventKind::Resource {
                action: ResourceAction::Removed,
                kind: ResourceKind::Worktree,
                name: path.display().to_string(),
                task: recorded_task(task),
            }],
            Self::DeleteBranch { task, branch } => vec![EventKind::Resource {
                action: ResourceAction::Removed,
                kind: ResourceKind::Branch,
                name: branch.clone(),
                task: recorded_task(task),
            }],
            Self::ExpireArchive { task, ref_name } => vec![EventKind::Resource {
                action: ResourceAction::Removed,
                kind: ResourceKind::ArchiveRef,
                name: ref_name.clone(),
                task: Some(task.clone()),
            }],
            Self::DeleteRemoteBranch { branch } => vec![EventKind::Resource {
                action: ResourceAction::Removed,
                kind: ResourceKind::RemoteBranch,
                name: branch.clone(),
                task: None,
            }],
            Self::ArchiveReviewPackets { dir, .. } => vec![EventKind::Resource {
                action: ResourceAction::Removed,
                kind: ResourceKind::ReviewPackets,
                name: dir.display().to_string(),
                task: None,
            }],
            // Not in the ledger: a past run's worktree, and a build directory,
            // are found on disk, and a cleanup they leave no record of is fine.
            Self::RemovePastWorktree { .. }
            | Self::KeepDirtyWorktree { .. }
            | Self::RemoveReviewCopy { .. }
            | Self::RemoveStaleFolder { .. }
            | Self::RemoveBuildOutput { .. }
            | Self::RemoveBuildCache { .. } => Vec::new(),
        }
    }

    /// The task this step is about, when it is about one.
    ///
    /// A remote branch belongs to the run rather than to a task, so it has
    /// none.
    pub fn task(&self) -> Option<&TaskId> {
        match self {
            Self::ArchiveRef { task, .. }
            | Self::RemoveWorktree { task, .. }
            | Self::DeleteBranch { task, .. }
            | Self::ExpireArchive { task, .. }
            | Self::RemoveReviewCopy { task, .. }
            | Self::RemoveBuildOutput { task, .. } => Some(task),
            Self::DeleteRemoteBranch { .. }
            | Self::ArchiveReviewPackets { .. }
            | Self::RemovePastWorktree { .. }
            | Self::KeepDirtyWorktree { .. }
            | Self::RemoveStaleFolder { .. }
            | Self::RemoveBuildCache { .. } => None,
        }
    }
}

/// What one executed action did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The step that ran.
    pub action: Action,
    /// The ledger events to append, in order, or the reason nothing was
    /// appended.
    pub result: Result<Vec<EventKind>, String>,
    /// True when the step deliberately left work in place (a worktree with
    /// uncommitted changes, or the branch it holds). The `Err` carries the
    /// reason, but it is not a failure and is not retried as one.
    pub kept: bool,
}

/// Plans the janitor's work. Pure: no git, no filesystem, no clock.
///
/// A resource is only ever considered while it is `Live` and present in the
/// ledger, and only when its task is `Integrated` — or when the run is
/// finished and the task is not still `Working`. Expiring an archive ref
/// depends on the age of the event that created it, nothing else.
///
/// Per task the order is archive, then worktree, then branch: a branch that is
/// checked out in a worktree cannot be deleted before that worktree is gone,
/// and nothing may be deleted before its commits are held by an archive ref.
/// A task whose resources are being cleaned up never has its archive ref
/// expired in the same plan, so cleanup cannot delete its own safety net.
///
/// Three things happen at the run's level rather than a task's. A merged pull
/// request releases the integration worktree and its branch, cleaned up in the
/// same order; it releases the remote branches it pushed, deleted from `origin`
/// once the forge already holds their commits; and the end of the run makes its
/// review packet folder spent, so that folder is archived and deleted.
pub fn plan(
    state: &RunState,
    events: &[impl std::borrow::Borrow<Event>],
    layout: &Layout,
    now_ms: u64,
    archive_days: u32,
) -> Vec<Action> {
    let Some(run) = &state.run else {
        return Vec::new();
    };
    let mut per_task: BTreeMap<TaskId, DueResources> = BTreeMap::new();
    let mut stale: Vec<Action> = Vec::new();
    for ((kind, name), record) in state.resources.iter() {
        // An archived branch stays plannable for its deletion: a kept worktree
        // held it back, and once that worktree is gone nothing else would.
        let archived_branch =
            *kind == ResourceKind::Branch && record.status == ResourceStatus::Archived;
        if record.status != ResourceStatus::Live && !archived_branch {
            continue;
        }
        let Some(task) = record.task.clone() else {
            continue;
        };
        match kind {
            ResourceKind::Worktree => {
                if !cleanup_due(state, &task) {
                    continue;
                }
                let path = PathBuf::from(name);
                if !worktree::inside_root(&layout.root, &path) {
                    continue;
                }
                per_task.entry(task).or_default().worktree = Some(path);
            }
            ResourceKind::Branch => {
                if !cleanup_due(state, &task) || !layout.owns_branch(name) {
                    continue;
                }
                if archived_branch {
                    // Held only while a live worktree of the task still has it
                    // checked out; otherwise the archive is done and it can go.
                    let held = state.resources.iter().any(|((kind, _), other)| {
                        *kind == ResourceKind::Worktree
                            && other.status == ResourceStatus::Live
                            && other.task.as_ref() == Some(&task)
                    });
                    if !held {
                        per_task
                            .entry(task)
                            .or_default()
                            .archived_branches
                            .push(name.clone());
                    }
                    continue;
                }
                per_task
                    .entry(task)
                    .or_default()
                    .branches
                    .push(name.clone());
            }
            ResourceKind::ArchiveRef => {
                if !archive::is_archive_ref(name) {
                    continue;
                }
                let created = created_at(events, record.created_seq);
                if created.is_some_and(|at_ms| is_expired(at_ms, now_ms, archive_days)) {
                    stale.push(Action::ExpireArchive {
                        task,
                        ref_name: name.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    let mut actions = Vec::new();
    for (task, due) in per_task {
        let record = state.tasks.get(&task).map(|t| &**t);
        for branch in &due.branches {
            // A branch whose ref cannot be named is not archived at all, and its
            // deletion is then skipped with it: no ref is ever invented.
            let Some(ref_name) = task_archive_ref(layout, &run.run_id, record, &task, branch)
            else {
                continue;
            };
            actions.push(Action::ArchiveRef {
                task: task.clone(),
                branch: branch.clone(),
                ref_name,
            });
        }
        if let Some(path) = due.worktree {
            let spent = record.is_some_and(|entry| {
                entry.status == TaskStatus::Integrated && entry.nothing_to_merge.is_none()
            });
            actions.push(Action::RemoveWorktree {
                task: task.clone(),
                path,
                spent,
            });
        }
        // An archived branch is archived again before it goes: a commit made on
        // it after the first archive (the way to rescue a kept worktree's work)
        // would otherwise be deleted with it. Re-archiving the same tip is a
        // no-op; a newer tip moves the ref forward or takes a free one.
        for branch in &due.archived_branches {
            let Some(ref_name) = task_archive_ref(layout, &run.run_id, record, &task, branch)
            else {
                continue;
            };
            actions.push(Action::ArchiveRef {
                task: task.clone(),
                branch: branch.clone(),
                ref_name,
            });
        }
        for branch in due.branches.into_iter().chain(due.archived_branches) {
            actions.push(Action::DeleteBranch {
                task: task.clone(),
                branch,
            });
        }
    }
    // A merged pull request releases the run's own integration branch too: its
    // commits are on the base branch, so the worktree that carried them and
    // then the branch itself are spent. Archiving still comes first, as it does
    // per task, so the branch stays recoverable.
    if state.pr.as_ref().is_some_and(|pr| pr.merged)
        && let Some(run) = &state.run
        && layout.owns_branch(&run.integration_branch)
    {
        let branch_live = is_live(state, &ResourceKind::Branch, &run.integration_branch);
        let task = || INTEGRATION_TASK.to_string();
        // The branch is inside the namespace, so it has a ref; the lookup is
        // still matched rather than unwrapped, and a branch it refuses is never
        // archived with an invented name.
        if branch_live
            && let Ok(ref_name) = archive::archive_ref_for_branch(layout, &run.integration_branch)
        {
            actions.push(Action::ArchiveRef {
                task: task(),
                branch: run.integration_branch.clone(),
                ref_name,
            });
        }
        if let Some(path) = integration_worktree(state, layout, &run.run_id) {
            actions.push(Action::RemoveWorktree {
                task: task(),
                path,
                spent: true,
            });
        }
        if branch_live {
            actions.push(Action::DeleteBranch {
                task: task(),
                branch: run.integration_branch.clone(),
            });
        }
    }
    // A run that ended with no merged pull request (its base and integration
    // branch are one, or it was closed) still holds its integration worktree.
    // Nothing lands there again, so the janitor lists it and takes it away; the
    // branch is the person's and stays.
    // A merged pull request of a branch outside shprd's namespace (the person's
    // own integration branch) is the same: the worktree goes, the branch stays.
    // Only a merged run on shprd's own branch has it removed above.
    let removed_above = actions.iter().any(
        |action| matches!(action, Action::RemoveWorktree { task, .. } if task == INTEGRATION_TASK),
    );
    if state.finished
        && !removed_above
        && let Some(path) = integration_worktree(state, layout, &run.run_id)
    {
        actions.push(Action::RemoveWorktree {
            task: INTEGRATION_TASK.to_string(),
            path,
            spent: true,
        });
    }
    // A merged pull request releases what it pushed. The ledger must hold the
    // remote branch `Live` and the merge must name that exact branch as its
    // head: a stale or foreign name is never deleted from `origin`.
    //
    // Every task lands through its own pull request, so the run's is not the
    // only one that pushes a branch: a merged task pull request releases its
    // head the same way. Only the run's used to be planned, and a milestone
    // left every task branch on `origin` (S23).
    let merged_heads: BTreeMap<&str, &str> = state
        .pr
        .iter()
        .chain(state.tasks.values().filter_map(|task| task.pr.as_ref()))
        .filter(|pr| pr.merged)
        .map(|pr| (pr.head.as_str(), pr.url.as_str()))
        .collect();
    if !merged_heads.is_empty() {
        for ((kind, name), record) in state.resources.iter() {
            if *kind != ResourceKind::RemoteBranch
                || record.status != ResourceStatus::Live
                || !layout.owns_branch(name)
                || is_protected_branch(name)
                || !merged_heads.contains_key(name.as_str())
            {
                continue;
            }
            actions.push(Action::DeleteRemoteBranch {
                branch: name.clone(),
            });
        }
    }
    // A run's review packets are spent when the run ends. They are shprd's own
    // files, so the run id is the key, and the path is derived rather than read
    // from the ledger: a folder no earlier record held is cleaned all the same.
    if let Some(run) = &state.run
        && review_packets_due(state)
        && let Some(dir) = review_packets_dir(layout, &run.run_id)
    {
        actions.push(Action::ArchiveReviewPackets {
            run: run.run_id.clone(),
            dir,
        });
    }
    for action in stale {
        if actions
            .iter()
            .any(|planned| planned.task() == action.task())
        {
            continue;
        }
        actions.push(action);
    }
    actions
}

/// What one task's ledger says is safe to clean up.
#[derive(Debug, Default)]
struct DueResources {
    /// The worktree shprd created for it, when it is inside the root.
    worktree: Option<PathBuf>,
    /// The branches shprd created for it, inside the namespace.
    branches: Vec<String>,
    /// Branches already archived whose worktree is gone: deleted, not archived
    /// again.
    archived_branches: Vec<String>,
}

/// Executes `actions` against the repository at `repo`, one at a time.
///
/// A failing action does not stop the others; its [`Outcome`] carries the
/// reason instead of an event. A branch deletion whose own archive failed is
/// skipped, so a branch is never lost by a half-done cleanup — and only that
/// branch: another task's, or another branch's, cleanup still runs.
pub fn execute(repo: &Path, layout: &Layout, actions: &[Action]) -> Vec<Outcome> {
    let mut outcomes: Vec<Outcome> = Vec::with_capacity(actions.len());
    let mut failed_archive: Vec<String> = Vec::new();
    // Tasks whose archive failed keep their worktree; tasks whose worktree was
    // kept keep their branches (a branch cannot go while it is checked out).
    // The only copy of their work stays on disk.
    let mut unarchived_tasks: Vec<TaskId> = Vec::new();
    let mut kept_tasks: Vec<TaskId> = Vec::new();
    for action in actions {
        let mut kept = false;
        let result = match action {
            // The ref the plan named is the one written, so the archive and the
            // event it records can never disagree. A failed archive skips the
            // deletion that follows it.
            Action::ArchiveRef {
                branch, ref_name, ..
            } if {
                let git = Git::new(repo);
                !git.branch_exists(branch).unwrap_or(true)
                    && git
                        .run(&["rev-parse", "--verify", "-q", ref_name.as_str()])
                        .is_ok()
            } =>
            {
                // The branch is gone but its archive ref is there (an archived
                // branch deleted by hand): nothing left to archive, and the
                // deletion that follows records it as gone.
                Ok(Vec::new())
            }
            Action::ArchiveRef {
                task,
                branch,
                ref_name,
            } => archive::free_attempt_ref(repo, branch, ref_name)
                .and_then(|free| archive::archive_attempt(repo, branch, &free))
                .map(|done| {
                    // The ref actually written is the one recorded, even when
                    // the planned name held another commit and a later free one
                    // was used.
                    Action::ArchiveRef {
                        task: task.clone(),
                        branch: branch.clone(),
                        ref_name: done.ref_name,
                    }
                    .events()
                })
                .map_err(|err| {
                    failed_archive.push(branch.clone());
                    unarchived_tasks.push(task.clone());
                    err.to_string()
                }),
            Action::DeleteBranch { task, branch } => {
                if kept_tasks.contains(task) && !failed_archive.contains(branch) {
                    kept = true;
                    Err(format!("skipped: worktree of {task} was kept"))
                } else if failed_archive.contains(branch) {
                    Err(format!("skipped: no archive ref for {branch}"))
                } else if !layout.owns_branch(branch) {
                    Err(format!("branch {branch} is outside the shprd namespace"))
                } else {
                    worktree::delete_branch(repo, layout, branch)
                        .map(|()| action.events())
                        .map_err(|err| err.to_string())
                }
            }
            Action::RemoveWorktree { task, path, spent } => {
                if unarchived_tasks.contains(task) {
                    outcomes.push(Outcome {
                        action: action.clone(),
                        result: Err(format!("{}: kept, its archive failed", path.display())),
                        kept: false,
                    });
                    continue;
                }
                // Ignored build output is spent, so the removal is forced past
                // it. A tracked change or a new untracked file is not: it exists
                // nowhere else (the archive ref holds commits only), so a
                // worktree that is not spent keeps it and the step reports why.
                match has_uncommitted(path) {
                    Ok(true) if !*spent => {
                        kept = true;
                        kept_tasks.push(task.clone());
                        Err(format!(
                            "{}: kept, it has uncommitted changes or untracked files",
                            path.display()
                        ))
                    }
                    Err(err) => {
                        kept_tasks.push(task.clone());
                        Err(err)
                    }
                    _ => worktree::remove_worktree_only(repo, layout, path, true)
                        .map(|()| action.events())
                        .map_err(|err| err.to_string()),
                }
            }
            Action::DeleteRemoteBranch { branch } => {
                if !layout.owns_branch(branch) || is_protected_branch(branch) {
                    Err(format!("branch {branch} may not be deleted from origin"))
                } else {
                    match Git::new(repo).run(&["push", "origin", "--delete", branch]) {
                        Ok(_) => Ok(action.events()),
                        // The forge deletes a merged head by itself, and
                        // deleting what is gone is the goal reached.
                        Err(err) if err.to_string().contains("remote ref does not exist") => {
                            let _ = Git::new(repo).run(&[
                                "update-ref",
                                "-d",
                                &format!("refs/remotes/origin/{branch}"),
                            ]);
                            Ok(action.events())
                        }
                        Err(err) => Err(err.to_string()),
                    }
                }
            }
            Action::RemovePastWorktree { path } => {
                // Not forced past uncommitted work: a worktree that became dirty
                // (tracked change or untracked file) since the scan is refused.
                // Ignored build output is spent, so the removal itself is forced.
                match has_uncommitted(path) {
                    Ok(false) => worktree::remove_worktree_only(repo, layout, path, true)
                        .map(|()| action.events())
                        .map_err(|err| err.to_string()),
                    Ok(true) => Err(format!("{}: has uncommitted changes", path.display())),
                    Err(err) => Err(err),
                }
            }
            Action::KeepDirtyWorktree { .. } => Ok(Vec::new()),
            Action::RemoveBuildOutput { path, .. } => {
                if !worktree::inside_root(&layout.root, path)
                    || path.file_name().and_then(|part| part.to_str()) != Some("target")
                    || !path.join("CACHEDIR.TAG").is_file()
                {
                    Err(format!("{}: not a build output folder", path.display()))
                } else {
                    match std::fs::remove_dir_all(path) {
                        Ok(()) => Ok(Vec::new()),
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
                        Err(err) => Err(format!("{}: could not be removed: {err}", path.display())),
                    }
                }
            }
            Action::RemoveStaleFolder {
                path, kind, run, ..
            } => {
                let result = remove_stale_folder(repo, layout, run, path, *kind);
                // A task copy kept for uncommitted work is a choice, not a failure.
                kept = matches!(&result, Err(err) if err.contains(STALE_KEPT));
                result
            }
            Action::RemoveBuildCache { path, .. } => crate::build_cache::remove_dir(layout, path)
                .map(|_| Vec::new())
                .map_err(|err| format!("{}: could not be removed: {err}", path.display())),
            Action::RemoveReviewCopy { path, .. } => {
                remove_review_copy(repo, path);
                if std::fs::symlink_metadata(path).is_ok() {
                    Err(format!("{}: could not be removed", path.display()))
                } else {
                    Ok(action.events())
                }
            }
            Action::ExpireArchive { ref_name, .. } => archive::expire(repo, ref_name)
                .map(|()| action.events())
                .map_err(|err| err.to_string()),
            // The copy comes first and the deletion only after it: a folder
            // this step could not archive is left exactly where it was. A
            // folder that was already gone has nothing to record, so its step
            // succeeds with no event; a folder this step removed records that
            // removal, which is the audit trail the ledger keeps.
            Action::ArchiveReviewPackets { run, dir } => {
                match archive_review_packets(repo, layout, run, dir) {
                    Ok(true) => Ok(action.events()),
                    Ok(false) => Ok(Vec::new()),
                    Err(err) => Err(err),
                }
            }
        };
        outcomes.push(Outcome {
            action: action.clone(),
            result,
            kept,
        });
    }
    outcomes
}

/// Finds what the ledger cannot: worktrees of runs that are not the current
/// one, and build output of tasks whose attempt has handed in.
///
/// Reads the disk and git, so it is not part of the pure [`plan`]. Past-run
/// worktrees are the ones `git worktree list` reports under
/// `<root>/<repo_name>/<run>/` where `<run>` is not the current run; one with an
/// uncommitted tracked change is listed as [`Action::KeepDirtyWorktree`] and
/// never removed. A handed-in task (reported, passed or landed) of the current
/// run has its `target/` removed once it landed or was dropped; with
/// `free_on_pass` it also goes once the task's review passed. A worktree whose
/// task was only reported is left alone, because its reviewer or a reopened
/// worker may still be compiling in it. A reopened or sent-back task is no
/// longer passed, so it builds again as before.
pub fn scan(
    repo: &Path,
    layout: &Layout,
    repo_name: &str,
    state: &RunState,
    free_on_pass: bool,
) -> Vec<Action> {
    let Some(run) = &state.run else {
        return plan_stale_folders(
            layout,
            repo_name,
            state,
            &known_runs(repo),
            &[],
            STALE_GRACE,
        );
    };
    let base = layout.root.join(repo_name);
    // Git reports resolved paths (`/private/var`), the layout may not.
    let resolved_base = worktree::resolve(&base);
    let mut actions = Vec::new();
    let mut past: Vec<PathBuf> = Vec::new();
    let mut current: Vec<(String, PathBuf)> = Vec::new();
    if let Ok(listing) = Git::new(repo).run(&["worktree", "list", "--porcelain"]) {
        for line in listing.lines() {
            let Some(path) = line.strip_prefix("worktree ") else {
                continue;
            };
            let full = worktree::resolve(Path::new(path));
            let Ok(rest) = full.strip_prefix(&resolved_base) else {
                continue;
            };
            let rest = rest.to_path_buf();
            let path = base.join(&rest);
            let mut parts = rest.components();
            let Some(first) = parts.next() else {
                continue;
            };
            let second = parts.next();
            if !worktree::inside_root(&layout.root, &path) {
                continue;
            }
            if first.as_os_str().to_str() == Some(run.run_id.as_str()) {
                // A task worktree of the current run: its build output may go.
                if let Some(task) = second.and_then(|part| part.as_os_str().to_str()) {
                    current.push((task.to_string(), path));
                }
                continue;
            }
            past.push(path);
        }
    }
    past.sort();
    for path in &past {
        match has_uncommitted(path) {
            Ok(false) => actions.push(Action::RemovePastWorktree { path: path.clone() }),
            _ => actions.push(Action::KeepDirtyWorktree { path: path.clone() }),
        }
    }
    for ((kind, name), record) in state.resources.iter() {
        if let (ResourceKind::Worktree, ResourceStatus::Live, Some(task)) =
            (kind, &record.status, &record.task)
        {
            let path = PathBuf::from(name);
            if worktree::inside_root(&layout.root, &path)
                && !current.iter().any(|(_, known)| *known == path)
            {
                current.push((task.clone(), path));
            }
        }
    }
    // A landed or dropped task's reviews are over, so the disposable copies its
    // reviewers left (each with a full build) go; the packets stay. A review
    // still in progress belongs to a task that is neither, and is never listed.
    if let Some(dir) = review_packets_dir(layout, &run.run_id) {
        for packet in review_packet_folders(&dir) {
            let name = packet.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let Some(task) = packet_task(name) else {
                continue;
            };
            let spent = state.tasks.get(task).is_some_and(|entry| {
                matches!(entry.status, TaskStatus::Integrated | TaskStatus::Dropped)
            });
            let copy = packet.join(REVIEW_COPY_DIR);
            if spent && std::fs::symlink_metadata(&copy).is_ok_and(|meta| meta.is_dir()) {
                actions.push(Action::RemoveReviewCopy {
                    task: task.to_string(),
                    bytes: dir_size(&copy),
                    path: copy,
                });
            }
        }
    }
    for (task, path) in current {
        let handed_in = state.tasks.get(&task).is_some_and(|entry| {
            matches!(
                entry.status,
                TaskStatus::Reported | TaskStatus::Passed | TaskStatus::Integrated
            )
        });
        if !handed_in || past.contains(&path) {
            continue;
        }
        // A task that landed or was dropped is gone for good and nothing will
        // compile there again. A reported one may still be reviewed in that
        // worktree, and a reopened worker compiles there: removing its output
        // mid-build is what the next cargo run then rebuilds from nothing.
        let spent = matches!(
            state.tasks.get(&task).map(|entry| entry.status),
            Some(TaskStatus::Integrated | TaskStatus::Dropped)
        ) || (free_on_pass
            && state.tasks.get(&task).map(|entry| entry.status) == Some(TaskStatus::Passed));
        if !spent {
            continue;
        }
        let target = path.join("target");
        let is_dir = std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_dir());
        // Only a build tool's own cache folder: cargo tags `target/` with
        // CACHEDIR.TAG, so a tracked or hand-made `target` directory is not
        // build output and is left alone.
        if is_dir && target.join("CACHEDIR.TAG").is_file() {
            actions.push(Action::RemoveBuildOutput {
                task,
                bytes: dir_size(&target),
                path: target,
            });
        }
    }
    actions.extend(plan_stale_folders(
        layout,
        repo_name,
        state,
        &known_runs(repo),
        &past,
        STALE_GRACE,
    ));
    actions.extend(plan_build_cache(layout, repo_name, state, false));
    actions
}

/// How long a folder of a run no log names must have sat untouched before it is
/// swept: two checkouts of one repository name share a worktree folder, so the
/// other one's live run looks unknown from here.
pub const STALE_GRACE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// The runs this repository's logs name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownRuns {
    /// Runs of the archived logs (`.shprd/runs/*.jsonl`): closed.
    pub closed: std::collections::BTreeSet<String>,
    /// False when a log could not be read: then no run is called unknown.
    pub complete: bool,
}

/// Reads the run ids of `<repo>/.shprd/runs/*.jsonl`.
pub fn known_runs(repo: &Path) -> KnownRuns {
    use shprd_core::log::EventLog;

    let mut known = KnownRuns {
        closed: Default::default(),
        complete: true,
    };
    let dir = repo.join(".shprd").join("runs");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return known,
        Err(_) => {
            known.complete = false;
            return known;
        }
    };
    for path in entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
    {
        let loaded = EventLog::load(&path);
        match loaded
            .as_ref()
            .ok()
            .and_then(|snapshot| snapshot.state().ok())
        {
            Some(state) => {
                if let Some(run) = &state.run {
                    known.closed.insert(run.run_id.clone());
                }
            }
            None => known.complete = false,
        }
    }
    known
}

/// How a folder named `name` under the worktree root or the review folder is
/// seen: `None` when it must not be touched.
fn stale_run(
    name: &str,
    state: &RunState,
    known: &KnownRuns,
    path: &Path,
    grace: std::time::Duration,
) -> Option<bool> {
    if name.starts_with('.') || !worktree::valid_id(name) {
        return None;
    }
    // The open run is live; a finished current run is the ledger plan's.
    if state.run.as_ref().is_some_and(|run| run.run_id == name) {
        return None;
    }
    if known.closed.contains(name) {
        return Some(true);
    }
    if !known.complete {
        return None;
    }
    // Unknown: only once nothing has touched it for the grace period.
    let quiet = quiet_for(path, grace);
    quiet.then_some(false)
}

/// True when nothing under `path` (at any depth, links not followed) was
/// modified within `grace`. A folder's own mtime ignores edits to files deeper
/// in it, so the whole tree is read; the walk stops at the first recent entry,
/// and a tree too large to read in full counts as not quiet.
fn quiet_for(path: &Path, grace: std::time::Duration) -> bool {
    const LIMIT: usize = 200_000;
    let recent = |meta: &std::fs::Metadata| {
        meta.modified()
            .ok()
            .is_some_and(|at| at.elapsed().is_ok_and(|age| age < grace))
    };
    let mut stack = vec![path.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        if std::fs::symlink_metadata(&dir).is_ok_and(|meta| recent(&meta)) {
            return false;
        }
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            seen += 1;
            if seen > LIMIT {
                return false;
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if recent(&meta) {
                return false;
            }
            if meta.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    true
}

/// The sub-folders of `dir` that are plain folders (never a link).
fn plain_subdirs(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| std::fs::symlink_metadata(entry.path()).is_ok_and(|meta| meta.is_dir()))
        .filter_map(|entry| Some((entry.file_name().to_str()?.to_string(), entry.path())))
        .collect();
    out.sort();
    out
}

/// Plans the sweep of run folders on disk that belong to a closed run or to no
/// run any log names, under `<root>/<repo>/` and `<reviews>/<repo key>/`.
///
/// Never planned: the open run's folders, dotted folders (`.build-seed`,
/// `.build-cache`), links, and anything while a log could not be read (for a run
/// no log names). `past` are worktrees [`scan`] already plans. A run folder with
/// nothing in it is removed whatever its run. `grace` is how long a folder of an
/// unknown run must have sat untouched.
pub fn plan_stale_folders(
    layout: &Layout,
    repo_name: &str,
    state: &RunState,
    known: &KnownRuns,
    past: &[PathBuf],
    grace: std::time::Duration,
) -> Vec<Action> {
    let mut actions = Vec::new();
    let tasks_base = layout.root.join(repo_name);
    if worktree::inside_root(&layout.root, &tasks_base) {
        for (run, dir) in plain_subdirs(&tasks_base) {
            let live = state.run.as_ref().is_some_and(|open| open.run_id == run)
                || run.starts_with('.')
                || !worktree::valid_id(&run);
            if live {
                continue;
            }
            let children = plain_subdirs(&dir);
            let empty = std::fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_none());
            if empty {
                actions.push(Action::RemoveStaleFolder {
                    run,
                    path: dir,
                    bytes: 0,
                    kind: StaleKind::Empty,
                });
                continue;
            }
            if stale_run(&run, state, known, &dir, grace).is_none() {
                continue;
            }
            for (name, child) in children {
                if !worktree::valid_id(&name) || past.contains(&child) {
                    continue;
                }
                actions.push(Action::RemoveStaleFolder {
                    run: run.clone(),
                    bytes: dir_size(&child),
                    path: child,
                    kind: StaleKind::TaskCopy,
                });
            }
        }
    }
    // The review folders are keyed on the repository; without a key the root
    // holds every repository's, so nothing there is a run.
    if layout.repo_key().is_some() {
        let reviews = layout.reviews_root();
        for (run, dir) in plain_subdirs(&reviews) {
            if run.starts_with('.')
                || !worktree::valid_id(&run)
                || state.run.as_ref().is_some_and(|open| open.run_id == run)
            {
                continue;
            }
            let empty = std::fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_none());
            if empty {
                actions.push(Action::RemoveStaleFolder {
                    run,
                    path: dir,
                    bytes: 0,
                    kind: StaleKind::Empty,
                });
            } else if stale_run(&run, state, known, &dir, grace).is_some() {
                actions.push(Action::RemoveStaleFolder {
                    run,
                    bytes: dir_size(&dir),
                    path: dir,
                    kind: StaleKind::ReviewPackets,
                });
            }
        }
    }
    actions
}

/// Removes one planned stale folder, after checking again that it is shprd's own
/// and sits where the plan said.
fn remove_stale_folder(
    repo: &Path,
    layout: &Layout,
    run: &str,
    path: &Path,
    kind: StaleKind,
) -> Result<Vec<EventKind>, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("{}: could not be read: {err}", path.display())),
    };
    if !meta.is_dir() {
        return Err(format!("{}: not a folder", path.display()));
    }
    let reviews = layout.reviews_root();
    let under = |root: &Path| worktree::inside_root(root, path) && path != root;
    let name_ok = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| !name.starts_with('.') && worktree::valid_id(name));
    if !name_ok || !(under(&layout.root) || under(&reviews)) {
        return Err(format!("{}: not a run folder of shprd's", path.display()));
    }
    match kind {
        StaleKind::Empty => match std::fs::remove_dir(path) {
            Ok(()) => Ok(Vec::new()),
            // Something arrived since the plan: left for a later pass.
            Err(_) => Ok(Vec::new()),
        },
        StaleKind::ReviewPackets => {
            archive_review_packets(repo, layout, run, path).map(|_| Vec::new())
        }
        StaleKind::TaskCopy => {
            // A worktree git still lists, with an uncommitted change, is kept.
            let git_file = path.join(".git");
            if git_file.exists() && has_uncommitted(path) != Ok(false) {
                return Err(format!(
                    "{}: {STALE_KEPT}, it has uncommitted changes or git cannot inspect it",
                    path.display()
                ));
            }
            remove_review_copy(repo, path);
            if std::fs::symlink_metadata(path).is_ok() {
                std::fs::remove_dir_all(path)
                    .map_err(|err| format!("{}: could not be removed: {err}", path.display()))?;
            }
            let _ = Git::new(repo).run(&["worktree", "prune"]);
            // The run folder goes once its last task copy has.
            if let Some(parent) = path.parent() {
                let _ = std::fs::remove_dir(parent);
            }
            Ok(Vec::new())
        }
    }
}

/// The shared build caches (`tasks.build_cache`) that can go: every past run's,
/// and with `include_current` the open run's too, which only a start held by the
/// disk floor asks for. The open run's cache is kept while any task is `Working`,
/// because removing a build folder under a running build fails that build.
pub fn plan_build_cache(
    layout: &Layout,
    repo_name: &str,
    state: &RunState,
    include_current: bool,
) -> Vec<Action> {
    let current = state.run.as_ref().map(|run| run.run_id.as_str());
    let building = state
        .tasks
        .values()
        .any(|entry| entry.status == TaskStatus::Working);
    crate::build_cache::runs(layout, repo_name)
        .into_iter()
        .filter(|(run, _)| Some(run.as_str()) != current || (include_current && !building))
        .map(|(run, path)| Action::RemoveBuildCache {
            bytes: dir_size(&path),
            run,
            path,
        })
        .collect()
}

/// Total bytes freed by the build output, review-copy and build cache removals in `outcomes` that succeeded.
pub fn freed_bytes(outcomes: &[Outcome]) -> u64 {
    outcomes
        .iter()
        .filter(|outcome| outcome.result.is_ok())
        .filter_map(|outcome| match &outcome.action {
            Action::RemoveBuildOutput { bytes, .. }
            | Action::RemoveReviewCopy { bytes, .. }
            | Action::RemoveStaleFolder { bytes, .. }
            | Action::RemoveBuildCache { bytes, .. } => Some(*bytes),
            _ => None,
        })
        .sum()
}

/// True when the worktree at `path` has an uncommitted change or an untracked
/// (not ignored) file.
/// A folder that is gone has none.
fn has_uncommitted(path: &Path) -> Result<bool, String> {
    // No usable `.git` (missing, unreadable, or a gitfile pointing at an admin
    // folder that is gone): git cannot say what the folder holds, and it may
    // hold untracked work. Only a folder that is gone or truly empty is clean;
    // anything else is an error, so the caller keeps it.
    let dot_git = path.join(".git");
    let usable = match std::fs::read_to_string(&dot_git) {
        Ok(text) => text
            .trim()
            .strip_prefix("gitdir:")
            .is_some_and(|dir| Path::new(dir.trim()).exists()),
        Err(_) => dot_git.is_dir(),
    };
    if !usable {
        return match std::fs::read_dir(path) {
            Ok(mut entries) => {
                if entries.next().is_none() {
                    Ok(false)
                } else {
                    Err(format!(
                        "{}: kept, git cannot inspect it (no usable .git)",
                        path.display()
                    ))
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(format!("{}: kept, unreadable: {err}", path.display())),
        };
    }
    Git::new(path)
        .run(&["status", "--porcelain", "--untracked-files=normal"])
        .map(|out| !out.is_empty())
        .map_err(|err| err.to_string())
}

/// The size of a folder tree in bytes, never following a link.
pub fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => dir_size(&entry.path()),
            Ok(_) => entry.metadata().map(|meta| meta.len()).unwrap_or(0),
            Err(_) => 0,
        })
        .sum()
}

/// A byte count as `1.5 GB`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The task a resource event records, or `None` for a run-level resource.
///
/// The integration worktree and its branch belong to the run, so their removal
/// is recorded without a task, exactly as their creation was.
fn recorded_task(task: &TaskId) -> Option<TaskId> {
    if task == INTEGRATION_TASK {
        None
    } else {
        Some(task.clone())
    }
}

/// The archive ref a task's branch is kept under.
///
/// The task's own branch name is the one every attempt reuses, so it is archived
/// under the attempt that owns its tip: the highest the ledger records on that
/// branch, the task's latest attempt when it records none, and the first attempt
/// for a task no record survives for. One ref per attempt is what stops a retry
/// and the janitor from offering one ref two commits.
///
/// A branch the layout names differently — the extra `-retry` branch an older
/// shprd made — is not the task's own branch, so it keeps the ref derived from
/// its own name, which no attempt ref can collide with.
pub(crate) fn task_archive_ref(
    layout: &Layout,
    run: &str,
    record: Option<&Task>,
    task: &TaskId,
    branch: &str,
) -> Option<String> {
    if branch != layout.branch_name(run, task) {
        return archive::archive_ref_for_branch(layout, branch).ok();
    }
    let attempt = record
        .into_iter()
        .flat_map(|record| record.attempts.iter())
        .filter(|attempt| attempt.branch == branch)
        .map(|attempt| attempt.n)
        .max()
        .or_else(|| {
            record
                .and_then(Task::latest_attempt)
                .map(|attempt| attempt.n)
        })
        .unwrap_or(1);
    Some(archive::archive_ref_for_attempt(run, task, attempt))
}

/// True when the ledger holds `name` of `kind` as a `Live` resource.
fn is_live(state: &RunState, kind: &ResourceKind, name: &str) -> bool {
    state
        .resources
        .get(&(*kind, name.to_string()))
        .is_some_and(|record| record.status == ResourceStatus::Live)
}

/// The run's own integration worktree, when the ledger holds it `Live`.
///
/// It must sit at `<root>/<repo>/<run>/_int` inside the worktree root: anything
/// else is a human's worktree that happens to end in the same segment.
fn integration_worktree(state: &RunState, layout: &Layout, run_id: &str) -> Option<PathBuf> {
    let name = INTEGRATION_TASK;
    state
        .resources
        .iter()
        .filter(|((kind, _), record)| {
            *kind == ResourceKind::Worktree && record.status == ResourceStatus::Live
        })
        .map(|((_, path), _)| PathBuf::from(path))
        .find(|path| {
            path.file_name().and_then(|part| part.to_str()) == Some(name)
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|part| part.to_str())
                    == Some(run_id)
                && worktree::inside_root(&layout.root, path)
        })
}

/// Archives one review packet folder and deletes it, returning whether there
/// was a folder to remove.
///
/// A missing folder is not an error: a second apply finds nothing to do and
/// records nothing. The path is `<home>/.shprd/reviews/<run>` with a validated
/// run id, so it is always shprd's own folder — which is why a run that finished
/// before any earlier record existed still has its folder cleaned.
fn archive_review_packets(
    repo: &Path,
    layout: &Layout,
    run: &str,
    dir: &Path,
) -> Result<bool, String> {
    // `symlink_metadata` rather than `is_dir`: a link is never followed out of
    // shprd's own folder, so a replacement link is reported, not archived.
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => Some(meta),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(format!("{}: could not be read: {err}", dir.display())),
    };
    let Some(meta) = meta else {
        return Ok(false);
    };
    if !meta.is_dir() {
        return Err(format!("{}: not a folder", dir.display()));
    }
    let archived = review_archive_dir(layout, run)
        .ok_or_else(|| format!("{run}: not a usable run id for an archive path"))?;
    // A reviewer's disposable copy of the code (with its build output) is not
    // part of the packet: it is dropped, never archived.
    // Its proof copies go the same way: a review's verdict is long recorded.
    for packet in review_packet_folders(dir) {
        remove_review_copy(repo, &packet.join(REVIEW_COPY_DIR));
        let proof = packet.join("proof");
        if std::fs::symlink_metadata(&proof).is_ok_and(|meta| meta.is_dir()) {
            let _ = std::fs::remove_dir_all(&proof);
        }
    }
    archive::archive_dir(dir, &archived).map_err(|err| err.to_string())?;
    std::fs::remove_dir_all(dir)
        .map_err(|err| format!("{}: could not be removed: {err}", dir.display()))?;
    Ok(true)
}

/// The folder name of a reviewer's disposable copy inside its packet.
const REVIEW_COPY_DIR: &str = "worktree";

/// The packet folders (`<task>-a<N>`) directly inside a run's review folder,
/// paired by [`packet_task`] with the task they belong to.
fn review_packet_folders(run_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(run_dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .and_then(packet_task)
                .is_some()
                && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
        })
        .collect();
    out.sort();
    out
}

/// The task a packet folder name (`<task>-a<N>`) belongs to.
fn packet_task(name: &str) -> Option<&str> {
    let (task, attempt) = name.rsplit_once("-a")?;
    (!task.is_empty() && !attempt.is_empty() && attempt.bytes().all(|b| b.is_ascii_digit()))
        .then_some(task)
}

/// Removes one reviewer copy: a git worktree first, then whatever is left.
///
/// A link is never followed, and a path that is not a folder is left alone.
fn remove_review_copy(repo: &Path, copy: &Path) {
    if !std::fs::symlink_metadata(copy).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    if let Some(path) = copy.to_str() {
        let _ = Git::new(repo).run(&["worktree", "remove", "--force", path]);
    }
    if std::fs::symlink_metadata(copy).is_ok() {
        let _ = std::fs::remove_dir_all(copy);
    }
    let _ = Git::new(repo).run(&["worktree", "prune"]);
}

/// True when a run's review packet folder is spent: the run has finished.
///
/// The packets feed the pull request body and the review gate, so a run that
/// has not finished keeps its folders untouched — merged or not. Only the end
/// of the run makes them somebody else's cleanup.
pub fn review_packets_due(state: &RunState) -> bool {
    state.finished
}

/// The folder holding a run's review packets:
/// `<home>/.shprd/reviews/[<repo key>/]<run>`.
///
/// The layout's root is always `<home>/.shprd/wt`, so its parent is the shprd
/// state directory the `reviews` folder sits beside. The repository is part of
/// the key when the layout names one: one service serves several repositories,
/// and two of them can both hold a run `r1` whose reviewer wrote findings. A run
/// id that is not a plain identifier has no folder: it must never name a path.
pub fn review_packets_dir(layout: &Layout, run: &str) -> Option<PathBuf> {
    if !worktree::valid_id(run) {
        return None;
    }
    let reviews = layout.root.parent()?.join("reviews");
    Some(match layout.repo_key() {
        Some(key) => reviews.join(key).join(run),
        None => reviews.join(run),
    })
}

/// Where a run's review packets are archived:
/// `<home>/.shprd/archive/reviews/[<repo key>/]<run>`.
///
/// It sits beside the worktree root rather than inside it, so the archive is
/// not mistaken for a worktree the janitor may remove, and it carries the same
/// repository key as the folder it archives.
pub fn review_archive_dir(layout: &Layout, run: &str) -> Option<PathBuf> {
    if !worktree::valid_id(run) {
        return None;
    }
    let archive = layout.root.parent()?.join("archive").join("reviews");
    Some(match layout.repo_key() {
        Some(key) => archive.join(key).join(run),
        None => archive.join(run),
    })
}

/// True for the branches a run is cut from, which shprd deletes nowhere.
fn is_protected_branch(branch: &str) -> bool {
    matches!(branch, "main" | "master")
}

/// True when the task's resources are free to go: it landed or a human dropped
/// it, or the run is over and nothing is still working on it.
///
/// A dropped task is spent like an integrated one. Nobody is going to push its
/// branch now, so the worktree and the branch are only storage — and the plan
/// archives the branch before either is removed, so whatever the task did is
/// still recoverable with `shprd restore`. Keeping them until the run ended
/// would leave a dropped task's worktree in the way of nothing, but it would
/// also leave it on disk for ever in a run a human kept working in.
///
/// The plan is folded state and the log, nothing else: it has no mux in reach
/// and cannot ask whether a tab for the task is still open. It does not have to
/// — `shprd drop` closes the task's worker and reviewer tabs and refuses the
/// drop when the host keeps one, so a task in this state has no agent left to
/// type into the worktree this removes.
fn cleanup_due(state: &RunState, task: &TaskId) -> bool {
    match state.tasks.get(task) {
        Some(record) => {
            matches!(record.status, TaskStatus::Integrated | TaskStatus::Dropped)
                || (state.finished && record.status != TaskStatus::Working)
        }
        None => state.finished,
    }
}

/// When the creation that made the current record was appended, if the log
/// still holds it.
///
/// The record carries the seq of its own `Created` event, so a resource that
/// was removed and created again is aged from the re-creation rather than from
/// the first time it existed.
fn created_at(events: &[impl std::borrow::Borrow<Event>], seq: u64) -> Option<u64> {
    shprd_core::event::by_seq(events, seq).map(|event| event.at_ms)
}

/// True when an archive ref created at `created_ms` has outlived
/// `archive_days`.
fn is_expired(created_ms: u64, now_ms: u64, archive_days: u32) -> bool {
    let window = u64::from(archive_days).saturating_mul(MILLIS_PER_DAY);
    now_ms.saturating_sub(created_ms) > window
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use shprd_core::state::{PrInfo, RunInfo};

    /// The retention window a plan needs; review packets never use it.
    const DAYS: u32 = 30;

    /// A run state with nothing but the run in it, finished or not, with an
    /// optional merged pull request.
    fn a_run(finished: bool, merged: bool) -> RunState {
        RunState {
            run: Some(RunInfo {
                run_id: "r1".to_string(),
                repo: "/tmp/repo".to_string(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m1".to_string(),
            }),
            finished,
            pr: merged.then(|| PrInfo {
                number: 7,
                url: "https://example.invalid/pr/7".to_string(),
                head: "shprd/r1/int".to_string(),
                approved_head: None,
                merged: true,
            }),
            ..RunState::default()
        }
    }

    /// A temp home with one review packet in `<reviews>/r1/T1-a1/`.
    fn home_with_packets() -> (tempfile::TempDir, Layout, PathBuf) {
        let temp = match tempfile::tempdir() {
            Ok(temp) => temp,
            Err(err) => panic!("tempdir: {err}"),
        };
        let layout = Layout::default_for_home(temp.path());
        let dir = match review_packets_dir(&layout, "r1") {
            Some(dir) => dir,
            None => panic!("a plain run id must have a reviews folder"),
        };
        let packet = dir.join("T1-a1");
        if let Err(err) = fs::create_dir_all(&packet) {
            panic!("mkdir {}: {err}", packet.display());
        }
        if let Err(err) = fs::write(packet.join("findings.json"), "{}") {
            panic!("write findings: {err}");
        }
        (temp, layout, dir)
    }

    /// The archive folder a run's packets go to, panicking when it has none.
    fn archive_of(layout: &Layout, run: &str) -> PathBuf {
        match review_archive_dir(layout, run) {
            Some(path) => path,
            None => panic!("a plain run id must have an archive folder"),
        }
    }

    #[test]
    fn a_merged_run_on_a_persons_branch_still_has_its_int_worktree_removed() {
        let (_home, layout, _dir) = home_with_packets();
        let path = layout.path("repo", "r1", "_int");
        let mut state = a_run(true, true);
        std::sync::Arc::make_mut(&mut state.resources).insert(
            (ResourceKind::Worktree, path.display().to_string()),
            shprd_core::state::ResourceRecord {
                task: None,
                status: ResourceStatus::Live,
                created_seq: 1,
            },
        );
        let actions = plan(&state, &[] as &[Event], &layout, 1_000, DAYS);
        let removed = actions
            .iter()
            .filter(|a| matches!(a, Action::RemoveWorktree { path: p, .. } if *p == path))
            .count();
        assert_eq!(removed, 1, "{actions:?}");
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, Action::DeleteBranch { .. })),
            "the person's branch stays: {actions:?}"
        );
    }

    #[test]
    fn a_finished_run_plans_its_review_packet_folder_without_touching_it() {
        let (_home, layout, dir) = home_with_packets();
        let state = a_run(true, false);

        let actions = plan(&state, &[] as &[Event], &layout, 1_000, DAYS);
        assert_eq!(actions.len(), 1, "{actions:?}");
        match &actions[0] {
            Action::ArchiveReviewPackets { run, dir: planned } => {
                assert_eq!(run, "r1");
                assert_eq!(planned, &dir);
            }
            other => panic!("expected review packets, got {other:?}"),
        }
        assert!(dir.is_dir(), "a plan deletes nothing");
        assert!(
            !archive_of(&layout, "r1").exists(),
            "a plan archives nothing"
        );
    }

    #[test]
    fn archiving_a_finished_runs_packets_leaves_the_review_copies_out() {
        let (_home, layout, dir) = home_with_packets();
        let copy = dir.join("T1-a1").join(REVIEW_COPY_DIR);
        fs::create_dir_all(copy.join("target")).unwrap_or_else(|e| panic!("{e}"));
        fs::write(copy.join("target/big"), "x").unwrap_or_else(|e| panic!("{e}"));
        let state = a_run(true, false);

        let actions = plan(&state, &[] as &[Event], &layout, 1_000, DAYS);
        for outcome in execute(&layout.root, &layout, &actions) {
            assert!(outcome.result.is_ok(), "{outcome:?}");
        }
        assert!(!dir.exists());
        let archived = archive_of(&layout, "r1");
        assert!(archived.join("T1-a1/findings.json").is_file());
        assert!(
            !archived.join("T1-a1").join(REVIEW_COPY_DIR).exists(),
            "the copy and its build output are not archived"
        );
    }

    #[test]
    fn a_merged_run_that_has_not_finished_plans_no_review_packets() {
        let (_home, layout, dir) = home_with_packets();
        let state = a_run(false, true);

        let actions = plan(&state, &[] as &[Event], &layout, 1_000, DAYS);
        assert!(actions.is_empty(), "{actions:?}");
        assert!(
            dir.join("T1-a1/findings.json").is_file(),
            "an unfinished run keeps its packets, merged or not"
        );
    }

    #[test]
    fn a_run_that_has_not_finished_never_plans_or_touches_its_review_packets() {
        let (_home, layout, dir) = home_with_packets();
        let state = a_run(false, false);

        let actions = plan(&state, &[] as &[Event], &layout, 1_000, DAYS);
        assert!(actions.is_empty(), "{actions:?}");
        let outcomes = execute(&layout.root, &layout, &actions);
        assert!(outcomes.is_empty(), "{outcomes:?}");
        assert!(
            dir.join("T1-a1/findings.json").is_file(),
            "the folder must survive"
        );
    }

    #[test]
    fn applying_archives_the_review_packet_folder_before_deleting_it() {
        let (_home, layout, dir) = home_with_packets();
        let state = a_run(true, false);

        let actions = plan(&state, &[] as &[Event], &layout, 1_000, DAYS);
        let outcomes = execute(&layout.root, &layout, &actions);
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        let kinds = match &outcomes[0].result {
            Ok(kinds) => kinds,
            Err(err) => panic!("the step must succeed: {err}"),
        };
        assert_eq!(kinds.len(), 1, "{kinds:?}");
        match &kinds[0] {
            EventKind::Resource {
                action,
                kind,
                name,
                task,
            } => {
                assert_eq!(*action, ResourceAction::Removed);
                assert_eq!(*kind, ResourceKind::ReviewPackets);
                assert_eq!(name, &dir.display().to_string());
                assert_eq!(task, &None);
            }
            other => panic!("expected a resource event, got {other:?}"),
        }
        assert!(!dir.exists(), "the source folder must be gone");
        assert!(
            archive_of(&layout, "r1")
                .join("T1-a1/findings.json")
                .is_file(),
            "the archive holds the packet"
        );
    }

    #[test]
    fn a_failed_archive_leaves_the_review_packet_folder_in_place() {
        let (_home, layout, dir) = home_with_packets();
        let state = a_run(true, false);
        // A file where the archive folder belongs, so the copy cannot start.
        let shprd = match layout.root.parent() {
            Some(path) => path,
            None => panic!("the layout root has a parent"),
        };
        let blocker = shprd.join("archive");
        if let Err(err) = fs::write(&blocker, "not a folder") {
            panic!("write {}: {err}", blocker.display());
        }

        let actions = plan(&state, &[] as &[Event], &layout, 1_000, DAYS);
        let outcomes = execute(&layout.root, &layout, &actions);
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        assert!(outcomes[0].result.is_err(), "{outcomes:?}");
        assert!(
            dir.join("T1-a1/findings.json").is_file(),
            "a failed archive must not lose the folder"
        );
    }

    #[test]
    fn a_finished_run_cleans_a_review_folder_no_earlier_apply_recorded() {
        let (_home, layout, dir) = home_with_packets();
        // Finished without a record ever being written: no earlier apply adopted
        // the folder, and after `run finish` nothing may create one. The folder
        // is still shprd's own, so it is archived and deleted — and the removal
        // is recorded, because a cleanup the log cannot show cannot be audited.
        let state = a_run(true, false);

        let actions = plan(&state, &[] as &[Event], &layout, 1_000, DAYS);
        assert_eq!(actions.len(), 1, "{actions:?}");
        let outcomes = execute(&layout.root, &layout, &actions);
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        let kinds = match &outcomes[0].result {
            Ok(kinds) => kinds,
            Err(err) => panic!("a finished run's folder must be cleaned: {err}"),
        };
        assert_eq!(kinds.len(), 1, "the removal must be recorded: {kinds:?}");
        match &kinds[0] {
            EventKind::Resource {
                action,
                kind,
                name,
                task,
            } => {
                assert_eq!(*action, ResourceAction::Removed);
                assert_eq!(*kind, ResourceKind::ReviewPackets);
                assert_eq!(name, &dir.display().to_string());
                assert_eq!(task, &None);
            }
            other => panic!("expected a resource event, got {other:?}"),
        }
        assert!(!dir.exists(), "the folder must be gone");
        assert!(
            archive_of(&layout, "r1")
                .join("T1-a1/findings.json")
                .is_file(),
            "the packets must survive in the archive"
        );
    }

    #[test]
    fn a_second_apply_records_nothing_when_the_folder_is_already_gone() {
        let (_home, layout, _dir) = home_with_packets();
        let state = a_run(true, false);

        let actions = plan(&state, &[] as &[Event], &layout, 1_000, DAYS);
        let first = execute(&layout.root, &layout, &actions);
        assert_eq!(first.len(), 1, "{first:?}");
        assert!(
            first[0]
                .result
                .as_ref()
                .is_ok_and(|kinds| !kinds.is_empty())
        );

        let again = execute(&layout.root, &layout, &actions);
        assert_eq!(again.len(), 1, "{again:?}");
        match &again[0].result {
            Ok(kinds) => assert!(
                kinds.is_empty(),
                "nothing was removed, so nothing is recorded: {kinds:?}"
            ),
            Err(err) => panic!("a spent folder is not a failure: {err}"),
        }
    }
}
