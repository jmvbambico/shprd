//! The sweep of what landed: branches and worktrees of closed runs, and the
//! `origin` branches of tasks that already landed.
//!
//! The ledger-driven [`janitor`](crate::janitor) plan only knows the open run,
//! and only deletes an `origin` branch the ledger recorded. Everything shprd
//! pushed before that was recorded, and every run that has closed since, stays
//! where it is. This module reads git instead, and decides each branch and
//! worktree on one rule: it goes only when every commit it holds is already in
//! the integration branch it landed on (or the base branch), or its pull
//! request merged on the forge at exactly the commit the branch is at (shprd
//! squash-merges, so a task branch's own commits are never ancestors). A branch with a
//! commit nobody integrated, a worktree with an uncommitted change, a branch
//! shprd did not create, `main`, `integration/*` and `formula/*` are kept and
//! listed with the reason.
//!
//! Planning writes nothing. The one thing it may touch is the remote-tracking
//! refs of the closed runs' namespaces, refreshed with a fetch so a branch that
//! lives only on `origin` can be compared.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use shprd_core::event::ResourceKind;
use shprd_core::state::RunState;

use crate::archive;
use crate::forge::{Forge, MergedHeads};
use crate::git::Git;
use crate::janitor::{self, Action};
use crate::worktree::{self, Layout};

/// What a sweep step is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StepKind {
    /// A worktree directory.
    Worktree,
    /// A branch in the local repository.
    LocalBranch,
    /// A branch on `origin`.
    OriginBranch,
}

impl StepKind {
    /// The word the plan prints.
    pub fn label(self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::LocalBranch => "local branch",
            Self::OriginBranch => "origin branch",
        }
    }
}

/// One line of a sweep plan: something that goes, or something kept and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The run it belongs to.
    pub run: String,
    /// What it is.
    pub kind: StepKind,
    /// The worktree path or the branch name.
    pub name: String,
    /// True when the sweep removes it.
    pub remove: bool,
    /// Why it goes or stays.
    pub reason: String,
}

impl Step {
    /// The one-line text of the step.
    pub fn describe(&self) -> String {
        let verb = if self.remove { "remove" } else { "keep" };
        format!(
            "{verb} {} {} (run {}): {}",
            self.kind.label(),
            self.name,
            self.run,
            self.reason
        )
    }
}

/// What the sweep needs to know of one closed run, from its archived ledger.
#[derive(Debug, Clone)]
pub struct ClosedRun {
    /// The run id.
    pub run_id: String,
    /// The branch landed work was integrated on.
    pub integration_branch: String,
    /// The branch the run was cut from.
    pub base_branch: String,
    /// Branch names the ledger recorded: spawned attempts, resources, pull
    /// request heads. `work/*` names count only when recorded here.
    pub recorded: BTreeSet<String>,
    /// The folded ledger, for the archive ref of a task's branch.
    pub state: RunState,
}

impl ClosedRun {
    /// The run's facts from its folded ledger; `None` for a log with no run.
    pub fn from_state(state: &RunState) -> Option<ClosedRun> {
        let run = state.run.as_ref()?;
        let mut recorded = BTreeSet::new();
        for task in state.tasks.values() {
            for attempt in &task.attempts {
                recorded.insert(attempt.branch.clone());
            }
            if let Some(pr) = &task.pr {
                recorded.insert(pr.head.clone());
            }
        }
        if let Some(pr) = &state.pr {
            recorded.insert(pr.head.clone());
        }
        for (kind, name) in state.resources.keys() {
            if matches!(kind, ResourceKind::Branch | ResourceKind::RemoteBranch) {
                recorded.insert(name.clone());
            }
        }
        Some(ClosedRun {
            run_id: run.run_id.clone(),
            integration_branch: run.integration_branch.clone(),
            base_branch: run.base_branch.clone(),
            recorded,
            state: state.clone(),
        })
    }
}

/// True for the branches the sweep never deletes, whoever made them.
pub fn is_never_deleted(branch: &str) -> bool {
    matches!(branch, "main" | "master" | "HEAD")
        || branch.starts_with("integration/")
        || branch.starts_with("formula/")
}

/// The remote shprd pushes to.
const ORIGIN: &str = "origin";

/// Revisions a branch's work may already be in: the integration and base
/// branches, on `origin` and local, and `main`. Only the ones that exist, and
/// never `skip` itself.
pub fn targets(git: &Git, integration: &str, base: &str, skip: &str) -> Vec<String> {
    let mut names: Vec<&str> = vec![integration, base, "main"];
    names.dedup();
    let mut found: Vec<String> = Vec::new();
    for name in names {
        if name == skip {
            continue;
        }
        for rev in [
            format!("refs/remotes/{ORIGIN}/{name}"),
            format!("refs/heads/{name}"),
        ] {
            if git.rev_parse(&rev).is_ok() && !found.contains(&rev) {
                found.push(rev);
            }
        }
    }
    found
}

/// Whether everything at `sha` is already in one of `targets`.
///
/// Three ways, cheapest first: the tip is an ancestor (merged as it was); the
/// branch changed nothing of its own since it left the target; merging it into
/// the target gives the target's own tree (a squash merge). Returns the target
/// that holds it, or `Err` with a short reason naming the commits left.
pub fn landed(git: &Git, sha: &str, targets: &[String]) -> Result<String, String> {
    if targets.is_empty() {
        return Err("no integration or base branch to compare with".to_string());
    }
    for target in targets {
        if git
            .run(&["merge-base", "--is-ancestor", sha, target])
            .is_ok()
        {
            return Ok(target.clone());
        }
        let Ok(cut) = git.run(&["merge-base", target, sha]) else {
            continue;
        };
        if cut.is_empty() {
            continue;
        }
        if git.run(&["diff", "--quiet", &cut, sha]).is_ok() {
            return Ok(target.clone());
        }
        if let Ok(tree) = git.run(&["merge-tree", "--write-tree", target, sha])
            && let Ok(target_tree) = git.rev_parse(&format!("{target}^{{tree}}"))
            && tree.lines().next() == Some(target_tree.as_str())
        {
            return Ok(target.clone());
        }
    }
    let ahead = targets
        .first()
        .and_then(|target| {
            git.run(&["rev-list", "--count", &format!("{target}..{sha}")])
                .ok()
        })
        .unwrap_or_else(|| "some".to_string());
    Err(format!(
        "{ahead} commit(s) not contained in {}",
        targets.join(", ")
    ))
}

/// The forge's list of merged pull requests, asked at most once and only when a
/// branch fails the git rules, so a sweep of branches that all landed as plain
/// merges never touches the network.
pub struct MergedLookup<'a> {
    forge: Option<&'a dyn Forge>,
    loaded: OnceCell<Result<MergedHeads, String>>,
}

impl<'a> MergedLookup<'a> {
    /// A lookup over `forge`; `None` means there is no forge to ask.
    pub fn new(forge: Option<&'a dyn Forge>) -> Self {
        Self {
            forge,
            loaded: OnceCell::new(),
        }
    }

    fn heads(&self) -> Result<&MergedHeads, String> {
        self.loaded
            .get_or_init(|| match self.forge {
                Some(forge) => forge.merged_heads().map_err(|err| err.to_string()),
                None => Err(String::from("no forge")),
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

/// [`landed`], plus one more proof: the branch has a pull request the forge
/// merged, and the branch tip is that pull request's merged head. A branch with
/// commits after the merged head is kept and says so. With no forge, or a forge
/// that cannot be asked, the git-only verdict stands and the reason says so.
pub fn landed_or_merged(
    git: &Git,
    branch: &str,
    sha: &str,
    targets: &[String],
    merged: &MergedLookup<'_>,
) -> Result<String, String> {
    let why = match landed(git, sha, targets) {
        Ok(into) => return Ok(into),
        Err(why) => why,
    };
    match merged.heads() {
        Ok(heads) => match heads.get(branch) {
            Some(oids) if oids.contains(sha) => {
                Ok("its pull request merged on the forge at this commit".to_string())
            }
            Some(_) => Err(format!(
                "{why}; its tip is ahead of its merged pull request"
            )),
            None => Err(why),
        },
        Err(err) => Err(format!(
            "{why} (pull requests not checked, git-only rules used: {err})"
        )),
    }
}

/// The remote-tracking ref of `branch`, when `origin` is known to have it.
fn tracking(git: &Git, branch: &str) -> Option<String> {
    git.rev_parse(&format!("refs/remotes/{ORIGIN}/{branch}"))
        .ok()
}

/// The local branch's tip.
fn local_tip(git: &Git, branch: &str) -> Option<String> {
    git.rev_parse(&format!("refs/heads/{branch}")).ok()
}

/// Branch names under `refs` with the given prefix, with `strip` taken off.
fn branches_under(git: &Git, refs: &str, prefix: &str, strip: &str) -> Vec<String> {
    let pattern = format!("{refs}{prefix}");
    let Ok(listing) = git.run(&["for-each-ref", "--format=%(refname)", &pattern]) else {
        return Vec::new();
    };
    listing
        .lines()
        .filter_map(|line| line.strip_prefix(strip))
        .map(str::to_string)
        .collect()
}

/// A worktree git lists: its path, and the branch or commit it holds.
#[derive(Debug, Clone)]
struct Listed {
    path: PathBuf,
    branch: Option<String>,
    head: Option<String>,
}

fn listed_worktrees(git: &Git) -> Vec<Listed> {
    let Ok(text) = git.run(&["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    let mut out: Vec<Listed> = Vec::new();
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            out.push(Listed {
                path: PathBuf::from(path),
                branch: None,
                head: None,
            });
        } else if let Some(last) = out.last_mut() {
            if let Some(sha) = line.strip_prefix("HEAD ") {
                last.head = Some(sha.to_string());
            } else if let Some(name) = line.strip_prefix("branch refs/heads/") {
                last.branch = Some(name.to_string());
            }
        }
    }
    out
}

/// True when the worktree has a tracked change or an untracked file.
fn dirty(path: &Path) -> Result<bool, String> {
    if !path.exists() {
        return Ok(false);
    }
    match Git::new(path).run(&["status", "--porcelain", "--untracked-files=normal"]) {
        Ok(out) => Ok(!out.trim().is_empty()),
        Err(err) => Err(err.to_string()),
    }
}

/// Plans the sweep of closed runs. Writes nothing except the remote-tracking
/// refs: with `fetch`, the closed runs' namespaces and integration branches are
/// refreshed from `origin` first (a failed fetch is reported as a kept step per
/// origin branch rather than guessed around).
pub fn plan_closed_runs(
    repo: &Path,
    layout: &Layout,
    repo_name: &str,
    runs: &[ClosedRun],
    fetch: bool,
    forge: Option<&dyn Forge>,
) -> Vec<Step> {
    let git = Git::new(repo);
    let has_origin = git.run(&["remote", "get-url", ORIGIN]).is_ok();
    let merged = MergedLookup::new(if has_origin { forge } else { None });
    let mut steps: Vec<Step> = Vec::new();
    let listed = listed_worktrees(&git);
    let base_dir = worktree::resolve(&layout.root.join(repo_name));
    for run in runs {
        let prefix = format!("{}{}/", layout.namespace, run.run_id);
        let fetched = if fetch && has_origin {
            let mut args: Vec<String> = vec![
                "fetch".into(),
                "--quiet".into(),
                "--no-tags".into(),
                "--prune".into(),
                ORIGIN.into(),
                format!("+refs/heads/{prefix}*:refs/remotes/{ORIGIN}/{prefix}*"),
            ];
            for name in [&run.integration_branch, &run.base_branch] {
                args.push(format!("+refs/heads/{name}:refs/remotes/{ORIGIN}/{name}"));
            }
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            git.run(&refs).map_err(|err| err.to_string())
        } else {
            Ok(String::new())
        };
        // Candidates: what the ledger recorded (inside shprd's names or a
        // `work/` branch) and everything under the run's own namespace.
        let mut names: BTreeSet<String> = BTreeSet::new();
        for name in &run.recorded {
            if layout.owns_branch(name) || name.starts_with("work/") {
                names.insert(name.clone());
            }
        }
        names.extend(branches_under(&git, "refs/heads/", &prefix, "refs/heads/"));
        names.extend(branches_under(
            &git,
            &format!("refs/remotes/{ORIGIN}/"),
            &prefix,
            &format!("refs/remotes/{ORIGIN}/"),
        ));
        names.retain(|name| !is_never_deleted(name));

        let mut kept_worktree_of: BTreeSet<String> = BTreeSet::new();
        // Worktrees under <root>/<repo>/<run>/.
        let run_dir = base_dir.join(&run.run_id);
        for entry in &listed {
            let full = worktree::resolve(&entry.path);
            if !full.starts_with(&run_dir) || full == run_dir {
                continue;
            }
            let shown = entry.path.display().to_string();
            let tip = entry
                .branch
                .as_deref()
                .and_then(|name| local_tip(&git, name))
                .or_else(|| entry.head.clone());
            let skip = entry.branch.clone().unwrap_or_default();
            let verdict = match dirty(&entry.path) {
                Err(err) => Err(format!("cannot read its state: {err}")),
                Ok(true) => Err("uncommitted changes or untracked files".to_string()),
                Ok(false) => match tip {
                    Some(sha) => {
                        let goes = targets(&git, &run.integration_branch, &run.base_branch, &skip);
                        landed_or_merged(&git, &skip, &sha, &goes, &merged)
                            .map(|into| format!("its work is in {into}"))
                    }
                    None => Ok("nothing checked out".to_string()),
                },
            };
            match verdict {
                Ok(reason) => steps.push(Step {
                    run: run.run_id.clone(),
                    kind: StepKind::Worktree,
                    name: shown,
                    remove: true,
                    reason,
                }),
                Err(reason) => {
                    if let Some(branch) = &entry.branch {
                        kept_worktree_of.insert(branch.clone());
                    }
                    steps.push(Step {
                        run: run.run_id.clone(),
                        kind: StepKind::Worktree,
                        name: shown,
                        remove: false,
                        reason,
                    });
                }
            }
        }
        let removed_trees: BTreeSet<String> = steps
            .iter()
            .filter(|step| step.kind == StepKind::Worktree && step.remove && step.run == run.run_id)
            .map(|step| step.name.clone())
            .collect();
        for name in names {
            let goes = targets(&git, &run.integration_branch, &run.base_branch, &name);
            if let Some(sha) = local_tip(&git, &name) {
                let holder = listed.iter().find(|e| e.branch.as_deref() == Some(&name));
                let verdict = if kept_worktree_of.contains(&name) {
                    Err("checked out in a worktree that is kept".to_string())
                } else if let Some(held) =
                    holder.filter(|held| !removed_trees.contains(&held.path.display().to_string()))
                {
                    Err(format!("checked out at {}", held.path.display()))
                } else {
                    landed_or_merged(&git, &name, &sha, &goes, &merged)
                        .map(|into| format!("its work is in {into}"))
                };
                steps.push(step_of(run, StepKind::LocalBranch, &name, verdict));
            }
            if let Some(sha) = tracking(&git, &name) {
                let verdict = match &fetched {
                    Err(err) => Err(format!("origin could not be fetched: {err}")),
                    Ok(_) => landed_or_merged(&git, &name, &sha, &goes, &merged)
                        .map(|into| format!("its work is in {into}")),
                };
                steps.push(step_of(run, StepKind::OriginBranch, &name, verdict));
            }
        }
    }
    steps
}

fn step_of(run: &ClosedRun, kind: StepKind, name: &str, verdict: Result<String, String>) -> Step {
    let (remove, reason) = match verdict {
        Ok(reason) => (true, reason),
        Err(reason) => (false, reason),
    };
    Step {
        run: run.run_id.clone(),
        kind,
        name: name.to_string(),
        remove,
        reason,
    }
}

/// The result of carrying out one step.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// The step.
    pub step: Step,
    /// `Ok` when it was done (or already gone); `Err` with the reason.
    pub result: Result<(), String>,
}

/// Carries out the removals in `steps`: worktrees first, then local branches
/// (archived first), then `origin` branches. Kept steps are skipped.
pub fn apply(repo: &Path, layout: &Layout, runs: &[ClosedRun], steps: &[Step]) -> Vec<Outcome> {
    let git = Git::new(repo);
    let mut order: Vec<&Step> = steps.iter().filter(|step| step.remove).collect();
    order.sort_by_key(|step| step.kind);
    let mut out = Vec::new();
    for step in order {
        let result = match step.kind {
            StepKind::Worktree => {
                let path = PathBuf::from(&step.name);
                // Re-checked at the last moment: a worktree that became dirty
                // since the plan is kept.
                match dirty(&path) {
                    Ok(false) => worktree::remove_worktree_only(repo, layout, &path, true)
                        .map_err(|err| err.to_string()),
                    Ok(true) => Err("it has uncommitted changes now".to_string()),
                    Err(err) => Err(err),
                }
            }
            StepKind::LocalBranch => {
                if is_never_deleted(&step.name)
                    || !(layout.owns_branch(&step.name) || step.name.starts_with("work/"))
                {
                    Err("not a branch shprd created".to_string())
                } else if let Some(held) = worktree::checked_out_at(&git, &step.name) {
                    Err(format!("still checked out at {}", held.display()))
                } else {
                    archive_and_delete(&git, repo, layout, runs, step)
                }
            }
            StepKind::OriginBranch => {
                if is_never_deleted(&step.name)
                    || !(layout.owns_branch(&step.name) || step.name.starts_with("work/"))
                {
                    Err("not a branch shprd created".to_string())
                } else {
                    delete_remote(&git, &step.name)
                }
            }
        };
        out.push(Outcome {
            step: step.clone(),
            result,
        });
    }
    out
}

/// The archive ref for a swept branch: a task's attempt ref when the ledger
/// has the task, else the branch-derived one.
fn archive_ref_for(layout: &Layout, runs: &[ClosedRun], step: &Step) -> Option<String> {
    let run = runs.iter().find(|run| run.run_id == step.run)?;
    let owner = run.state.tasks.values().find(|task| {
        task.attempts
            .iter()
            .any(|attempt| attempt.branch == step.name)
    });
    match owner {
        Some(task) => {
            janitor::task_archive_ref(layout, &run.run_id, Some(&**task), &task.id, &step.name)
        }
        None => archive::archive_ref_for_branch(layout, &step.name).ok(),
    }
}

fn archive_and_delete(
    git: &Git,
    repo: &Path,
    layout: &Layout,
    runs: &[ClosedRun],
    step: &Step,
) -> Result<(), String> {
    if !git
        .branch_exists(&step.name)
        .map_err(|err| err.to_string())?
    {
        return Ok(());
    }
    // A branch with a name an archive ref can be made for is archived first, so
    // `shprd restore` still works; one that cannot be named (a `work/` branch)
    // is wholly contained in the integration branch, which is the safety net.
    if let Some(ref_name) = archive_ref_for(layout, runs, step) {
        archive::free_attempt_ref(repo, &step.name, &ref_name)
            .and_then(|free| archive::archive_attempt(repo, &step.name, &free))
            .map_err(|err| format!("not archived, so kept: {err}"))?;
    }
    git.run(&["branch", "-D", &step.name])
        .map(|_| ())
        .map_err(|err| err.to_string())
}

/// Deletes a branch on `origin`; one that is already gone counts as deleted.
fn delete_remote(git: &Git, branch: &str) -> Result<(), String> {
    match git.run(&["push", ORIGIN, "--delete", branch]) {
        Ok(_) => Ok(()),
        Err(err) => {
            let text = err.to_string();
            if text.contains("remote ref does not exist") {
                // Gone already (the forge deletes merged heads itself): drop
                // the stale tracking ref and call it done.
                let _ = git.run(&[
                    "update-ref",
                    "-d",
                    &format!("refs/remotes/{ORIGIN}/{branch}"),
                ]);
                Ok(())
            } else {
                Err(text)
            }
        }
    }
}

/// The `origin` branches of the open run's finished tasks that can go now.
///
/// For the engine's own pass: a task that landed or was dropped, whose branch
/// still has a remote-tracking ref and whose every commit is in the integration
/// or base branch. Local refs only, so a pass costs no network call.
pub fn landed_remote_branches(
    repo: &Path,
    layout: &Layout,
    state: &RunState,
    tasks: &BTreeSet<String>,
    forge: Option<&dyn Forge>,
) -> Vec<Action> {
    let merged = MergedLookup::new(forge);
    let Some(run) = &state.run else {
        return Vec::new();
    };
    let git = Git::new(repo);
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    for id in tasks {
        let Some(task) = state.tasks.get(id) else {
            continue;
        };
        names.insert(layout.branch_name(&run.run_id, id), id.clone());
        for attempt in &task.attempts {
            names.insert(attempt.branch.clone(), id.clone());
        }
        if let Some(pr) = &task.pr {
            names.insert(pr.head.clone(), id.clone());
        }
    }
    let mut actions = Vec::new();
    for name in names.keys() {
        if !layout.owns_branch(name) || is_never_deleted(name) {
            continue;
        }
        let Some(sha) = tracking(&git, name) else {
            continue;
        };
        let goes = targets(&git, &run.integration_branch, &run.base_branch, name);
        if landed_or_merged(&git, name, &sha, &goes, &merged).is_ok() {
            actions.push(Action::DeleteRemoteBranch {
                branch: name.clone(),
            });
        }
    }
    actions
}

/// Keeps, out of the engine's per-task actions, every task whose local branch
/// still holds a commit that is in neither the integration nor the base branch.
///
/// Returns the actions that may run and one line per task kept back. A branch
/// that no longer exists has nothing to protect.
pub fn keep_unlanded(
    repo: &Path,
    layout: &Layout,
    state: &RunState,
    actions: Vec<Action>,
    forge: Option<&dyn Forge>,
) -> (Vec<Action>, Vec<String>) {
    let Some(run) = &state.run else {
        return (actions, Vec::new());
    };
    let git = Git::new(repo);
    let merged = MergedLookup::new(forge);
    let mut held: BTreeMap<String, String> = BTreeMap::new();
    let mut verdicts: BTreeMap<String, bool> = BTreeMap::new();
    let mut check = |task: &str| -> bool {
        if let Some(known) = verdicts.get(task) {
            return *known;
        }
        let mut branches = vec![layout.branch_name(&run.run_id, task)];
        if let Some(entry) = state.tasks.get(task) {
            branches.extend(entry.attempts.iter().map(|attempt| attempt.branch.clone()));
        }
        let mut ok = true;
        for branch in branches {
            let Some(sha) = local_tip(&git, &branch) else {
                continue;
            };
            let goes = targets(&git, &run.integration_branch, &run.base_branch, &branch);
            if let Err(why) = landed_or_merged(&git, &branch, &sha, &goes, &merged) {
                held.insert(task.to_string(), format!("{branch}: {why}"));
                ok = false;
                break;
            }
        }
        verdicts.insert(task.to_string(), ok);
        ok
    };
    let mut run_these = Vec::new();
    for action in actions {
        let allowed = match action.task() {
            Some(task) => check(task),
            None => true,
        };
        if allowed {
            run_these.push(action);
        }
    }
    let notes = held
        .into_iter()
        .map(|(task, why)| format!("kept {task}: {why}"))
        .collect();
    (run_these, notes)
}
