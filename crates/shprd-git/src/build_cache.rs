//! One build cache for the tasks of a run, so a second task's first build
//! reuses what the first one compiled.
//!
//! Every task works in a worktree of its own, and a build tool keeps its output
//! beside the sources, so each worktree would compile the whole project again.
//! `tasks.build_cache` names the environment variables the build tools read a
//! cache folder from; shprd points each of them at a folder shared by the run
//! (`<worktree root>/<repo>/.build-cache/<run>/<variable>`) when it starts a
//! worker or runs the repository's checks. `auto` (the default) finds the tool
//! from the worktree's files, `off` shares nothing.
//!
//! The folder belongs to the run: [`remove_run`] deletes it when the run closes,
//! and the janitor deletes past runs' folders and, under the disk floor, the
//! current run's while nothing is building.

use std::path::{Path, PathBuf};

use crate::worktree::{Layout, inside_root};

/// The folder a run's shared caches live in, under the worktree root.
const CACHE_DIR: &str = ".build-cache";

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

/// The environment a process in `worktree` is started with so its build tools
/// share the run's cache: each variable of `setting` set to its own folder under
/// the run's. Empty when the setting shares nothing here.
pub fn env(
    setting: &str,
    worktree: &Path,
    layout: &Layout,
    repo_name: &str,
    run: &str,
) -> Vec<(String, Option<String>)> {
    let dir = run_dir(layout, repo_name, run);
    variables(setting, worktree)
        .into_iter()
        .map(|var| {
            let folder = dir.join(var.to_ascii_lowercase());
            (var, Some(folder.display().to_string()))
        })
        .collect()
}

/// The environment for a check of one task's tree: like [`env`], but each
/// variable's folder belongs to that task alone (`<run>/task-<task>/<variable>`).
///
/// A check that builds a merged tree (the task with the latest integration
/// branch) must compile exactly that tree, so it never shares build output with
/// another task's check or with the run's worker builds, which hold other
/// trees' artifacts. The folder is under the run's, so closing the run and the
/// janitor remove it with the rest.
pub fn env_for_task(
    setting: &str,
    worktree: &Path,
    layout: &Layout,
    repo_name: &str,
    run: &str,
    task: &str,
) -> Vec<(String, Option<String>)> {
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
    let dir = run_dir(layout, repo_name, run).join(format!("task-{plain}"));
    variables(setting, worktree)
        .into_iter()
        .map(|var| {
            let folder = dir.join(var.to_ascii_lowercase());
            (var, Some(folder.display().to_string()))
        })
        .collect()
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
    fn env_points_each_variable_at_its_own_folder_of_the_run() {
        let root = tempfile::tempdir().expect("tempdir");
        let wt = tempfile::tempdir().expect("tempdir");
        let layout = layout(root.path());
        let pairs = env("GOCACHE,CARGO_TARGET_DIR", wt.path(), &layout, "repo", "r1");
        let base = root.path().join("repo").join(".build-cache").join("r1");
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
    }

    #[test]
    fn two_tasks_of_a_run_get_the_same_folder_and_two_runs_do_not() {
        let root = tempfile::tempdir().expect("tempdir");
        let layout = layout(root.path());
        let a = tempfile::tempdir().expect("tempdir");
        let b = tempfile::tempdir().expect("tempdir");
        for wt in [&a, &b] {
            std::fs::write(wt.path().join("Cargo.toml"), "").expect("write");
        }
        let first = env("auto", a.path(), &layout, "repo", "r1");
        assert_eq!(first, env("auto", b.path(), &layout, "repo", "r1"));
        assert_ne!(first, env("auto", a.path(), &layout, "repo", "r2"));
    }

    #[test]
    fn a_task_check_gets_a_folder_of_its_own() {
        let root = tempfile::tempdir().expect("tempdir");
        let layout = layout(root.path());
        let wt = tempfile::tempdir().expect("tempdir");
        std::fs::write(wt.path().join("Cargo.toml"), "").expect("write");
        let one = env_for_task("auto", wt.path(), &layout, "repo", "r1", "SHP-1");
        let two = env_for_task("auto", wt.path(), &layout, "repo", "r1", "SHP-2");
        let shared = env("auto", wt.path(), &layout, "repo", "r1");
        assert_ne!(one, two);
        assert_ne!(one, shared);
        let folder = one[0].1.clone().expect("set");
        assert!(
            folder.contains("r1/task-SHP-1/cargo_target_dir"),
            "{folder}"
        );
        assert!(env_for_task("off", wt.path(), &layout, "repo", "r1", "SHP-1").is_empty());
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
