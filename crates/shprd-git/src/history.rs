//! Which folders are a task's own, for the session history agent programs kept
//! in them.
//!
//! An agent program (Claude, pi, Codex, …) remembers every conversation by the
//! folder it ran in, and a task runs in two kinds of folder shprd makes: the
//! worktree, `<root>/<repo>/<run>/<task>`, and each reviewer's packet folder,
//! `<reviews>/<run>/<task>-a<N>` (with its disposable copy of the code,
//! `…/worktree`). Only those paths may ever have their history deleted: this
//! module is what proves it, from the layout and shapes alone. It never lists the
//! person's own projects, the coordinator's folder or another repository's.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use shprd_core::event::ResourceKind;
use shprd_core::state::{ResourceStatus, RunState, TaskStatus};

use crate::worktree::{self, Layout};

/// The folder name of a reviewer's disposable copy inside its packet.
const REVIEW_COPY: &str = "worktree";

/// The plain names of `rest`'s components, or `None` when it holds anything but
/// plain names (a `..`, a root, a prefix).
fn names(rest: &Path) -> Option<Vec<&str>> {
    rest.components()
        .map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect()
}

/// Whether `name` is one plain path component: a repository's folder name may
/// hold spaces or any other character, but never a separator or a `..`.
fn plain_name(name: &str) -> bool {
    matches!(names(Path::new(name)).as_deref(), Some([only]) if *only == name)
}

/// Whether `path` is exactly a task's own folder: a task worktree of
/// `repo_name`, a reviewer's packet folder, or its disposable copy.
///
/// "Exactly" is the point: a folder inside one of these, a folder above one, a
/// sibling and a lookalike elsewhere are all refused, and so is any name that is
/// not a valid run or task id.
pub fn is_task_folder(layout: &Layout, repo_name: &str, path: &Path) -> bool {
    let resolved = worktree::resolve(path);
    let worktrees = worktree::resolve(&layout.root.join(repo_name));
    if let Some(parts) = resolved.strip_prefix(&worktrees).ok().and_then(names)
        && let [run, task] = parts.as_slice()
    {
        return plain_name(repo_name) && worktree::valid_id(run) && worktree::valid_id(task);
    }
    let reviews = worktree::resolve(&layout.reviews_root());
    let Some(parts) = resolved.strip_prefix(&reviews).ok().and_then(names) else {
        return false;
    };
    match parts.as_slice() {
        [run, packet] | [run, packet, REVIEW_COPY] => {
            worktree::valid_id(run) && packet_of(packet).is_some()
        }
        _ => false,
    }
}

/// The task a packet folder name (`<task>-a<N>`) is for.
fn packet_of(name: &str) -> Option<&str> {
    let (task, attempt) = name.rsplit_once("-a")?;
    (worktree::valid_id(task)
        && !attempt.is_empty()
        && attempt.bytes().all(|byte| byte.is_ascii_digit()))
    .then_some(task)
}

/// The tasks whose work is over: landed, or dropped.
pub fn spent_tasks(state: &RunState) -> BTreeSet<String> {
    state
        .tasks
        .values()
        .filter(|task| matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped))
        .map(|task| task.id.clone())
        .collect()
}

/// The folders of one reviewer attempt: its packet and the copy inside it.
///
/// Only folders [`is_task_folder`] accepts are returned.
pub fn review_folders(
    layout: &Layout,
    repo_name: &str,
    run: &str,
    task: &str,
    attempt: u32,
) -> Vec<PathBuf> {
    let packet = layout
        .reviews_root()
        .join(run)
        .join(format!("{task}-a{attempt}"));
    [packet.join(REVIEW_COPY), packet]
        .into_iter()
        .filter(|path| is_task_folder(layout, repo_name, path))
        .collect()
}

/// Every folder `tasks` of `state`'s run ran an agent in: the worktree, every
/// attempt's recorded worktree, every worktree the ledger holds for the task, and
/// each attempt's reviewer folders.
///
/// Only folders [`is_task_folder`] accepts are returned, each once.
pub fn task_folders(
    layout: &Layout,
    repo_name: &str,
    state: &RunState,
    tasks: &BTreeSet<String>,
) -> Vec<PathBuf> {
    let Some(run) = state.run.as_ref().map(|run| run.run_id.as_str()) else {
        return Vec::new();
    };
    let mut found: BTreeSet<PathBuf> = BTreeSet::new();
    for id in tasks {
        let Some(task) = state.tasks.get(id) else {
            continue;
        };
        found.insert(layout.path(repo_name, run, id));
        for attempt in &task.attempts {
            found.insert(PathBuf::from(&attempt.worktree));
            found.extend(review_folders(layout, repo_name, run, id, attempt.n));
        }
    }
    for ((kind, name), record) in state.resources.iter() {
        if *kind == ResourceKind::Worktree
            && record.status != ResourceStatus::Live
            && record
                .task
                .as_ref()
                .is_some_and(|task| tasks.contains(task.as_str()))
        {
            found.insert(PathBuf::from(name));
        }
    }
    found
        .into_iter()
        .filter(|path| is_task_folder(layout, repo_name, path))
        .collect()
}

/// The task of `tasks` that `folder` belongs to: a worktree is named for its
/// task, a reviewer's folder for its task and attempt.
pub fn owner_of(folder: &Path, tasks: &BTreeSet<String>) -> Option<String> {
    folder
        .components()
        .rev()
        .filter_map(|part| part.as_os_str().to_str())
        .find_map(|name| {
            if tasks.contains(name) {
                return Some(name.to_owned());
            }
            packet_of(name)
                .filter(|task| tasks.contains(*task))
                .map(str::to_owned)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> (tempfile::TempDir, Layout) {
        let home = tempfile::tempdir().unwrap_or_else(|err| panic!("{err}"));
        let layout = Layout::default_for_home(home.path());
        (home, layout)
    }

    #[test]
    fn only_a_tasks_own_folders_are_accepted() {
        let (_home, layout) = layout();
        let wt = layout.root.join("repo");
        assert!(is_task_folder(&layout, "repo", &wt.join("r1/SHP-7")));
        // A repository folder named with a space or a plus sign is still one.
        for name in ["My Project", "foo+bar", "répo"] {
            let own = layout.root.join(name).join("r1/SHP-7");
            assert!(is_task_folder(&layout, name, &own), "{name}");
        }
        assert!(!is_task_folder(
            &layout,
            "..",
            &layout.root.join("../r1/SHP-7")
        ));
        let reviews = layout.reviews_root();
        assert!(is_task_folder(
            &layout,
            "repo",
            &reviews.join("r1/SHP-7-a2")
        ));
        assert!(is_task_folder(
            &layout,
            "repo",
            &reviews.join("r1/SHP-7-a2/worktree")
        ));
    }

    #[test]
    fn everything_else_is_refused() {
        let (home, layout) = layout();
        let wt = layout.root.join("repo");
        let reviews = layout.reviews_root();
        for path in [
            // Inside, above and beside a task folder.
            wt.join("r1/SHP-7/crates"),
            wt.join("r1"),
            wt.clone(),
            layout.root.clone(),
            wt.join("r1/SHP-7/../SHP-8"),
            // Another repository's.
            layout.root.join("other/r1/SHP-7"),
            // Reviews: a run folder, an attempt-less name, a deeper path.
            reviews.join("r1"),
            reviews.join("r1/SHP-7"),
            reviews.join("r1/SHP-7-a2/other"),
            reviews.join("r1/SHP-7-a2/worktree/src"),
            reviews.join("r1/SHP-7-aX"),
            // The person's own projects and the coordinator's folder.
            home.path().join("projects/shprd"),
            PathBuf::from("/"),
            PathBuf::from("relative/r1/SHP-7"),
        ] {
            assert!(
                !is_task_folder(&layout, "repo", &path),
                "{}",
                path.display()
            );
        }
    }
}
