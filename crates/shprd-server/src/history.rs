//! Deleting the session history agent programs kept for a task's folders.
//!
//! The harness definitions say where each program keeps its history
//! ([`shprd_agents::history`]); the layout says which folders are a task's own
//! ([`shprd_git::history`]). This is the join: a folder that is not exactly a
//! task's worktree or review folder is dropped before anything is looked for,
//! and each deletion comes back as the resource event the ledger records, like a
//! worktree removal.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use shprd_agents::history::Found;
use shprd_agents::spec::HarnessSpec;
use shprd_agents::transcript::Roots;
use shprd_core::event::{EventKind, ResourceAction, ResourceKind, TaskId};
use shprd_core::state::RunState;
use shprd_git::worktree::Layout;

/// How long a record must have been left alone before it is deleted: a session
/// whose window was only just closed may still be writing its last lines.
pub const QUIET: Duration = Duration::from_secs(120);

/// Where the agent programs keep their history, read from their definitions.
#[derive(Clone)]
pub struct HarnessHistory {
    /// The harness definitions.
    pub specs: Vec<HarnessSpec>,
    /// The home and data home the programs wrote under.
    pub roots: Roots,
    /// How long a record must have been left alone before it is deleted
    /// ([`QUIET`] in production).
    pub quiet: Duration,
}

impl std::fmt::Debug for HarnessHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HarnessHistory")
            .field("programs", &self.specs.len())
            .finish_non_exhaustive()
    }
}

/// One deletion that was tried.
#[derive(Debug, Clone)]
pub struct Cleared {
    /// What was found.
    pub found: Found,
    /// The task the folder belongs to, when the ledger knows it.
    pub task: Option<TaskId>,
    /// Whether it is gone.
    pub result: Result<(), String>,
}

impl Cleared {
    /// The ledger event of a deletion that succeeded.
    pub fn event(&self) -> Option<EventKind> {
        self.result.is_ok().then(|| EventKind::Resource {
            action: ResourceAction::Removed,
            kind: ResourceKind::HarnessHistory,
            name: self.found.describe(),
            task: self.task.clone(),
        })
    }
}

/// What one look for history found and did.
#[derive(Debug, Default)]
pub struct Pass {
    /// The deletions that were tried.
    pub cleared: Vec<Cleared>,
    /// The folders that still have history: it was written too recently, or its
    /// deletion failed. They are looked at again on a later pass.
    pub waiting: BTreeSet<PathBuf>,
}

impl HarnessHistory {
    /// Deletes the history kept for `folders` (each paired with its task).
    ///
    /// A folder that is not exactly a task's worktree or review folder of
    /// `repo_name` is skipped without a look. A record written within
    /// [`HarnessHistory::quiet`] is left, and its folder is reported as waiting.
    pub fn clear(
        &self,
        layout: &Layout,
        repo_name: &str,
        folders: &[(Option<TaskId>, PathBuf)],
    ) -> Pass {
        let quiet = self.quiet;
        let owners: BTreeMap<&PathBuf, &Option<TaskId>> = folders
            .iter()
            .filter(|(_, folder)| shprd_git::history::is_task_folder(layout, repo_name, folder))
            .map(|(task, folder)| (folder, task))
            .collect();
        let mut pass = Pass::default();
        if owners.is_empty() {
            return pass;
        }
        let dirs: Vec<PathBuf> = owners.keys().map(|dir| (*dir).clone()).collect();
        for found in shprd_agents::history::find(&self.specs, &self.roots, &dirs) {
            let task = owners.get(&found.dir).and_then(|task| (*task).clone());
            if !found.settled(quiet) {
                pass.waiting.insert(found.dir.clone());
                continue;
            }
            let result = found.remove();
            if result.is_err() {
                pass.waiting.insert(found.dir.clone());
            }
            pass.cleared.push(Cleared {
                found,
                task,
                result,
            });
        }
        pass
    }
}

/// One folder to look at, with where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Swept {
    /// The task, when the open ledger knows it (a closed run's tasks are not
    /// known to it).
    pub task: Option<TaskId>,
    /// The folder.
    pub folder: PathBuf,
    /// The closed run's ledger file name it came from; `None` for the open run.
    pub ledger: Option<String>,
}

/// The folders of every task that landed or was dropped: `open_tasks` of the open
/// run (the ones with nothing running) and every task of every closed run whose
/// ledger is kept under `<repo>/.shprd/runs`, except the ledgers named in `skip`
/// (the ones already swept clean).
///
/// A task of the open run carries its id (its removal is recorded against it);
/// one of a closed run has none, because the open ledger does not know it. Only
/// folders that are exactly a task's own are returned.
pub fn sweep_folders(
    layout: &Layout,
    repo: &Path,
    repo_name: &str,
    open: &RunState,
    open_tasks: &BTreeSet<String>,
    skip: &BTreeSet<String>,
) -> Vec<Swept> {
    let mut out: Vec<Swept> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut take = |state: &RunState, own: bool, tasks: BTreeSet<String>, ledger: Option<&str>| {
        for folder in shprd_git::history::task_folders(layout, repo_name, state, &tasks) {
            if !seen.insert(folder.clone()) {
                continue;
            }
            let task = own
                .then(|| shprd_git::history::owner_of(&folder, &tasks))
                .flatten();
            out.push(Swept {
                task,
                folder,
                ledger: ledger.map(str::to_owned),
            });
        }
    };
    take(open, true, open_tasks.clone(), None);
    let runs = repo.join(".shprd").join("runs");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&runs)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    files.sort();
    for path in files {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if skip.contains(&name) {
            continue;
        }
        if let Ok(snapshot) = shprd_core::log::EventLog::load(&path)
            && let Ok(state) = snapshot.state()
        {
            take(
                state,
                false,
                shprd_git::history::spent_tasks(state),
                Some(&name),
            );
        }
    }
    out
}

/// Which folders' history has been looked at and found gone, and which closed
/// runs' ledgers are entirely swept, kept between passes in the state directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Done {
    /// The repository these belong to.
    pub repo: String,
    /// Closed runs' ledger file names with no history left for any task.
    pub runs: BTreeSet<String>,
    /// Folders with no history left.
    pub folders: BTreeSet<String>,
}

/// The prefix of the record's file name in the state directory.
const PREFIX: &str = "history-";

impl Done {
    /// The record kept for `repo`, or an empty one.
    pub fn read(state_dir: &Path, repo: &Path) -> Self {
        let name = crate::pass::sibling_file_name(repo, PREFIX);
        std::fs::read_to_string(state_dir.join(name))
            .ok()
            .and_then(|text| serde_json::from_str::<Self>(&text).ok())
            .filter(|found| Path::new(&found.repo) == repo)
            .unwrap_or_else(|| Self {
                repo: repo.display().to_string(),
                ..Self::default()
            })
    }

    /// Writes the record into `state_dir`, replacing the previous one.
    pub fn write(&self, state_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(state_dir)?;
        let name = crate::pass::sibling_file_name(Path::new(&self.repo), PREFIX);
        let temporary = state_dir.join(format!("{name}.tmp"));
        let text = serde_json::to_string(self).map_err(std::io::Error::other)?;
        std::fs::write(&temporary, text)?;
        std::fs::rename(&temporary, state_dir.join(name))
    }
}
