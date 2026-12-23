//! Build folders for the tasks of a run.
//!
//! Every task works in a worktree of its own, and a build tool keeps its output
//! beside the sources. `tasks.build_cache` names the environment variables the
//! build tools read a folder from; shprd points each at a folder of the task's
//! own (`<worktree root>/<repo>/.build-cache/<run>/task-<task>/<variable>`) when
//! it starts a worker or runs the repository's checks. `auto` (the default)
//! finds the tool from the worktree's files, `off` sets nothing.
//!
//! Folders are never shared between tasks: cargo names the artifacts of a
//! workspace's path packages alike in every worktree. To spare a new task a full
//! build, its folder is *seeded* once from a copy of a landed task's build
//! (`<worktree root>/<repo>/.build-seed/<variable>`), cloned copy-on-write
//! (`cp -c`, no disk used until files change) and left empty off APFS. A fresh
//! checkout's sources are newer than the seed's artifacts, so cargo rebuilds the
//! workspace's own crates and reuses the dependencies.
//!
//! The folders belong to the run: [`remove_run`] deletes them when the run
//! closes, [`remove_for_worktree`] a task's own when its worktree goes, and the
//! janitor deletes past runs' folders and, under the disk floor, the current
//! run's while nothing is building.

use std::path::{Path, PathBuf};

use crate::worktree::{Layout, inside_root};

/// The folder a run's shared caches live in, under the worktree root.
const CACHE_DIR: &str = ".build-cache";

/// The folder, beside [`CACHE_DIR`], holding the seed builds new tasks start from.
const SEED_DIR: &str = ".build-seed";

/// Build tools `auto` recognises: a file in the worktree, and the variable the
/// tool reads its build folder from.
const AUTO: [(&str, &str); 1] = [("Cargo.toml", "CARGO_TARGET_DIR")];

/// Variables a person's setting may never point at a cache folder: they steer
/// the shell, the linker or shprd itself.
const FORBIDDEN: [&str; 7] = ["PATH", "HOME", "SHELL", "USER", "TMPDIR", "PWD", "IFS"];

/// The variables `setting` names for the worktree at `worktree`.
///
/// `auto` looks for the files in [`AUTO`]; `off` (or nothing) names none;
/// anything else is a list of variable names separated by commas or spaces. A
/// name that is not a plain variable name, or is one the shell depends on, is
/// skipped.
pub fn variables(setting: &str, worktree: &Path) -> Vec<String> {
    let setting = setting.trim();
    if setting.is_empty() || setting.eq_ignore_ascii_case("off") {
        return Vec::new();
    }
    if setting.eq_ignore_ascii_case("auto") {
        return AUTO
            .iter()
            .filter(|(file, _)| worktree.join(file).is_file())
            .map(|(_, var)| (*var).to_string())
            .collect();
    }
    let mut found: Vec<String> = Vec::new();
    for name in setting.split(|c: char| c == ',' || c.is_whitespace()) {
        if usable(name) && !found.iter().any(|known| known == name) {
            found.push(name.to_string());
        }
    }
    found
}

/// Whether `name` is a variable a cache folder may be set through.
fn usable(name: &str) -> bool {
    let mut chars = name.chars();
    let plain = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    plain
        && !FORBIDDEN.contains(&name)
        && !name.starts_with("SHPRD_")
        && !name.starts_with("LD_")
        && !name.starts_with("DYLD_")
}

/// The folder holding every shared cache of the repository's runs.
pub fn root(layout: &Layout, repo_name: &str) -> PathBuf {
    layout.root.join(repo_name).join(CACHE_DIR)
}

/// The folder holding one run's shared caches.
pub fn run_dir(layout: &Layout, repo_name: &str, run: &str) -> PathBuf {
    root(layout, repo_name).join(run)
}

/// The folder one task's build output lives in: `<run>/task-<task>`.
fn task_dir(layout: &Layout, repo_name: &str, run: &str, task: &str) -> PathBuf {
    let plain: String = task
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    run_dir(layout, repo_name, run).join(format!("task-{plain}"))
}

/// The environment a process of `task` in `worktree` is started with so its
/// build tools write to a folder of that task alone: each variable of `setting`
/// set to `<run>/task-<task>/<variable>`. A folder that does not exist yet is
/// seeded from [`seed_dir`] when that holds a build (see [`seed`]).
///
/// Cargo hashes a workspace's path packages by their path relative to the
/// workspace root, so every worktree's `shprd-core` has the same artifact name
/// and a shared target folder lets one task's build be reused, by modification
/// time, for another's different source. Every worktree (workers, checks, the
/// up-to-date check) therefore builds in its own folder. The folder is under the
/// run's, so closing the run, the janitor and [`remove_for_worktree`] remove it.
/// Empty when the setting names nothing here.
pub fn env(
    setting: &str,
    worktree: &Path,
    layout: &Layout,
    repo_name: &str,
    run: &str,
    task: &str,
) -> Vec<(String, Option<String>)> {
    let dir = task_dir(layout, repo_name, run, task);
    variables(setting, worktree)
        .into_iter()
        .map(|var| {
            let name = var.to_ascii_lowercase();
            let folder = dir.join(&name);
            seed(layout, repo_name, &name, &folder);
            (var, Some(folder.display().to_string()))
        })
        .collect()
}

/// The folder holding the seed build of variable folder `name`.
pub fn seed_dir(layout: &Layout, repo_name: &str, name: &str) -> PathBuf {
    layout.root.join(repo_name).join(SEED_DIR).join(name)
}

/// Copies `from` to `to` as a copy-on-write clone (`cp -c`); false when the
/// filesystem cannot clone (not APFS) or the copy failed, leaving nothing at `to`.
fn clone_dir(from: &Path, to: &Path) -> bool {
    let done = to
        .parent()
        .is_some_and(|p| std::fs::create_dir_all(p).is_ok())
        && std::process::Command::new("cp")
            .arg("-cR")
            .arg(from)
            .arg(to)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
    if !done {
        let _ = std::fs::remove_dir_all(to);
    }
    done
}

/// Seeds the task folder `folder` from the seed build of `name`, when `folder`
/// does not exist yet and a seed does. Off APFS (or with no seed) nothing is
/// made and the build starts empty.
fn seed(layout: &Layout, repo_name: &str, name: &str, folder: &Path) {
    let from = seed_dir(layout, repo_name, name);
    if !folder.exists() && from.is_dir() && inside_root(&layout.root, folder) {
        clone_dir(&from, folder);
    }
}

/// Keeps `folder`, a task's finished build, as the seed of `name`, replacing the
/// earlier seed. Does nothing when it cannot be cloned.
fn publish_seed(layout: &Layout, repo_name: &str, name: &str, folder: &Path) {
    if !folder.is_dir() || crate::janitor::dir_size(folder) == 0 {
        return;
    }
    let seed = seed_dir(layout, repo_name, name);
    let staging = seed.with_extension("new");
    let _ = std::fs::remove_dir_all(&staging);
    if clone_dir(folder, &staging) {
        let _ = std::fs::remove_dir_all(&seed);
        if std::fs::rename(&staging, &seed).is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
    }
}

/// Deletes the build folder of the task whose worktree was at `worktree`
/// (`<root>/<repo>/<run>/<task>`) and answers the bytes freed. Anything that is
/// not a worktree path under the root frees nothing.
pub fn remove_for_worktree(layout: &Layout, worktree: &Path) -> std::io::Result<u64> {
    let name = |p: Option<&Path>| {
        p.and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
    };
    let (Some(task), Some(run), Some(repo)) = (
        name(Some(worktree)),
        name(worktree.parent()),
        name(worktree.parent().and_then(Path::parent)),
    ) else {
        return Ok(0);
    };
    if worktree
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        != Some(layout.root.as_path())
        || run.starts_with('.')
    {
        return Ok(0);
    }
    let dir = task_dir(layout, &repo, &run, &task);
    // A finished build becomes the seed the next tasks start from.
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        publish_seed(layout, &repo, &name, &entry.path());
    }
    remove_dir(layout, &dir)
}

/// Deletes one run's shared caches and answers the bytes freed. A run with no
/// cache frees nothing; a folder outside the worktree root is never touched.
pub fn remove_run(layout: &Layout, repo_name: &str, run: &str) -> std::io::Result<u64> {
    if run.is_empty() || run.contains(['/', '\\']) || run == "." || run == ".." {
        return Ok(0);
    }
    let dir = run_dir(layout, repo_name, run);
    remove_dir(layout, &dir)
}

/// Deletes `dir` when it is a cache folder under the worktree root.
pub(crate) fn remove_dir(layout: &Layout, dir: &Path) -> std::io::Result<u64> {
    if !dir.is_dir() || !inside_root(&layout.root, dir) {
        return Ok(0);
    }
    let bytes = crate::janitor::dir_size(dir);
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(err) => Err(err),
    }
}

/// Every run that has a cache folder for `repo_name`: its id and folder.
pub fn runs(layout: &Layout, repo_name: &str) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(root(layout, repo_name))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            )
        })
        .collect();
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn layout(root: &Path) -> Layout {
        Layout {
            root: root.to_path_buf(),
            namespace: "shprd/".to_string(),
            pattern: None,
            repo: None,
        }
    }

    #[test]
    fn auto_finds_cargo_from_the_worktree_and_nothing_else() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(variables("auto", dir.path()).is_empty());
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\n").expect("write");
        assert_eq!(variables("auto", dir.path()), vec!["CARGO_TARGET_DIR"]);
        assert_eq!(variables(" AUTO ", dir.path()), vec!["CARGO_TARGET_DIR"]);
    }

    #[test]
    fn off_and_empty_share_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\n").expect("write");
        assert!(variables("off", dir.path()).is_empty());
        assert!(variables("", dir.path()).is_empty());
    }

    #[test]
    fn a_list_names_variables_and_skips_unsafe_ones() {
        let dir = tempfile::tempdir().expect("tempdir");
        let got = variables(
            "GOCACHE, SCCACHE_DIR PATH SHPRD_HOME LD_PRELOAD 9BAD a-b GOCACHE",
            dir.path(),
        );
        assert_eq!(got, vec!["GOCACHE", "SCCACHE_DIR"]);
    }

    #[test]
    fn env_points_each_variable_at_the_tasks_own_folder() {
        let root = tempfile::tempdir().expect("tempdir");
        let wt = tempfile::tempdir().expect("tempdir");
        let layout = layout(root.path());
        let pairs = env(
            "GOCACHE,CARGO_TARGET_DIR",
            wt.path(),
            &layout,
            "repo",
            "r1",
            "SHP-1",
        );
        let base = root
            .path()
            .join("repo")
            .join(".build-cache")
            .join("r1")
            .join("task-SHP-1");
        assert_eq!(
            pairs,
            vec![
                (
                    "GOCACHE".to_string(),
                    Some(base.join("gocache").display().to_string())
                ),
                (
                    "CARGO_TARGET_DIR".to_string(),
                    Some(base.join("cargo_target_dir").display().to_string())
                ),
            ]
        );
        assert!(env("off", wt.path(), &layout, "repo", "r1", "SHP-1").is_empty());
    }

    /// Two worktrees of one run, and of two runs, never share a target folder:
    /// cargo names their artifacts alike, so a shared folder crosses their builds.
    #[test]
    fn two_worktrees_never_share_a_target_dir() {
        let root = tempfile::tempdir().expect("tempdir");
        let layout = layout(root.path());
        let wt = tempfile::tempdir().expect("tempdir");
        std::fs::write(wt.path().join("Cargo.toml"), "").expect("write");
        let one = env("auto", wt.path(), &layout, "repo", "r1", "SHP-1");
        assert_ne!(one, env("auto", wt.path(), &layout, "repo", "r1", "SHP-2"));
        assert_ne!(one, env("auto", wt.path(), &layout, "repo", "r2", "SHP-1"));
        let folder = one[0].1.clone().expect("set");
        assert!(
            folder.contains("r1/task-SHP-1/cargo_target_dir"),
            "{folder}"
        );
        // An artifact one task's build leaves is not in the other's folder.
        let other = env("auto", wt.path(), &layout, "repo", "r1", "SHP-2");
        let (mine, theirs) = (
            PathBuf::from(&folder),
            PathBuf::from(other[0].1.clone().expect("set")),
        );
        std::fs::create_dir_all(&mine).expect("mkdir");
        std::fs::write(mine.join("libshprd_core.rlib"), b"SHP-1 build").expect("write");
        assert!(!theirs.join("libshprd_core.rlib").exists());
    }

    /// A landed task's build seeds the next task's folder (a clone), the other
    /// folders stay apart, and a task whose folder exists is never re-seeded.
    #[test]
    fn a_seeded_task_dir_is_used() {
        let root = tempfile::tempdir().expect("tempdir");
        let layout = layout(root.path());
        let wt = tempfile::tempdir().expect("tempdir");
        std::fs::write(wt.path().join("Cargo.toml"), "").expect("write");
        let first_wt = root.path().join("repo").join("r1").join("SHP-1");
        let first = env("auto", wt.path(), &layout, "repo", "r1", "SHP-1");
        let built = PathBuf::from(first[0].1.clone().expect("set"));
        std::fs::create_dir_all(built.join("debug")).expect("mkdir");
        std::fs::write(built.join("debug/dep.rlib"), vec![7u8; 4096]).expect("write");
        remove_for_worktree(&layout, &first_wt).expect("landed");
        assert!(!built.exists());
        let second = env("auto", wt.path(), &layout, "repo", "r1", "SHP-2");
        let seeded = PathBuf::from(second[0].1.clone().expect("set"));
        assert_ne!(seeded, built);
        let got = std::fs::read(seeded.join("debug/dep.rlib"));
        // `cp -c` clones on APFS; where it cannot the folder is simply empty.
        match got {
            Ok(bytes) => assert_eq!(bytes.len(), 4096),
            Err(_) if cfg!(target_os = "macos") => panic!("no clone on macOS"),
            Err(_) => {}
        }
        std::fs::create_dir_all(&seeded).expect("mkdir");
        std::fs::write(seeded.join("mine"), b"x").expect("write");
        env("auto", wt.path(), &layout, "repo", "r1", "SHP-2");
        assert!(seeded.join("mine").exists());
    }

    #[test]
    fn a_landed_tasks_build_folder_goes_and_the_others_stay() {
        let root = tempfile::tempdir().expect("tempdir");
        let layout = layout(root.path());
        let wt = root.path().join("repo").join("r1").join("SHP-1");
        for task in ["SHP-1", "SHP-2"] {
            let dir = task_dir(&layout, "repo", "r1", task).join("cargo_target_dir");
            std::fs::create_dir_all(&dir).expect("mkdir");
            std::fs::write(dir.join("a.o"), vec![0u8; 2048]).expect("write");
        }
        assert!(remove_for_worktree(&layout, &wt).expect("removed") >= 2048);
        assert!(!task_dir(&layout, "repo", "r1", "SHP-1").exists());
        assert!(task_dir(&layout, "repo", "r1", "SHP-2").exists());
        let outside = std::path::Path::new("/x/y/z");
        assert_eq!(remove_for_worktree(&layout, outside).expect("refused"), 0);
    }

    #[test]
    fn remove_run_deletes_only_that_runs_folder() {
        let root = tempfile::tempdir().expect("tempdir");
        let layout = layout(root.path());
        for run in ["r1", "r2"] {
            let dir = run_dir(&layout, "repo", run).join("cargo_target_dir");
            std::fs::create_dir_all(&dir).expect("mkdir");
            std::fs::write(dir.join("a.o"), vec![0u8; 2048]).expect("write");
        }
        let freed = remove_run(&layout, "repo", "r1").expect("removed");
        assert!(freed >= 2048);
        assert!(!run_dir(&layout, "repo", "r1").exists());
        assert!(run_dir(&layout, "repo", "r2").exists());
        assert_eq!(remove_run(&layout, "repo", "r1").expect("again"), 0);
        assert_eq!(remove_run(&layout, "repo", "../x").expect("refused"), 0);
        assert_eq!(runs(&layout, "repo").len(), 1);
    }
}
