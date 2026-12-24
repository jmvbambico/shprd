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
    run_dir(layout, repo_name, run).join(format!("task-{}", plain_task(task)))
}

/// `task` as a folder name.
fn plain_task(task: &str) -> String {
    task.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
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
        .flat_map(|var| {
            let name = var.to_ascii_lowercase();
            let folder = dir.join(&name);
            seed(layout, repo_name, &name, &folder);
            let mut pairs = vec![(var.clone(), Some(folder.display().to_string()))];
            // Incremental output is the bulk of a debug build and no other
            // task can reuse it: a task's folder holds none, so each running
            // task adds a bounded amount over the clone it started from.
            if var == "CARGO_TARGET_DIR" {
                pairs.push((
                    NO_INCREMENTAL.0.to_string(),
                    Some(NO_INCREMENTAL.1.to_string()),
                ));
            }
            pairs
        })
        .collect()
}

/// The variable and value that turn cargo's incremental compilation off.
const NO_INCREMENTAL: (&str, &str) = ("CARGO_INCREMENTAL", "0");

/// The folder holding the seed build of variable folder `name`.
pub fn seed_dir(layout: &Layout, repo_name: &str, name: &str) -> PathBuf {
    layout.root.join(repo_name).join(SEED_DIR).join(name)
}

/// Copies `from` to `to` as a copy-on-write clone (`cp -c`); false when the
/// filesystem cannot clone (not APFS) or the copy failed, leaving nothing at `to`.
fn clone_dir(from: &Path, to: &Path) -> bool {
    clone_with(from, to, "-cR")
}

/// [`clone_dir`] with the `cp` flags given (`-cRp` also keeps file times).
fn clone_with(from: &Path, to: &Path, flags: &str) -> bool {
    let done = to
        .parent()
        .is_some_and(|p| std::fs::create_dir_all(p).is_ok())
        && std::process::Command::new("cp")
            .arg(flags)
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

/// How a review copy's build output was seeded ([`seed_review_copy`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewSeed {
    /// The copy's `target` is a clone of the task's build folder.
    Seeded,
    /// No build to start from, or the filesystem cannot clone: the copy's
    /// build starts empty.
    Empty,
    /// The task's build was cloned and dropped: its fingerprints are newer than
    /// the copy's checkout, so cargo would have trusted binaries of other sources.
    Stale,
}

/// The folder holding the build output of the task's own worktree for build
/// folder `name` (`cargo_target_dir`), seeded or not.
pub fn task_build_dir(
    layout: &Layout,
    repo_name: &str,
    run: &str,
    task: &str,
    name: &str,
) -> PathBuf {
    task_dir(layout, repo_name, run, task).join(name)
}

/// Seeds the build output of a reviewer's disposable `copy` (cargo's `target`
/// folder in it) from `task_build`, the task's own build folder: a
/// copy-on-write clone that keeps file times, so cargo reuses the dependencies
/// and rebuilds only the task's own crates. The copy's build output is in the
/// copy, so discarding the copy removes it and the janitor counts its size.
///
/// A clone whose fingerprints are newer than the copy's checkout is dropped
/// ([`ReviewSeed::Stale`]); off APFS, or with no task build, nothing is made.
pub fn seed_review_copy(task_build: &Path, copy: &Path) -> ReviewSeed {
    let target = copy.join("target");
    if !task_build.is_dir() || target.exists() {
        return ReviewSeed::Empty;
    }
    if !clone_with(task_build, &target, "-cRp") {
        return ReviewSeed::Empty;
    }
    let checkout = oldest_source_time(copy);
    match (newest_fingerprint_time(&target), checkout) {
        (Some(print), Some(source)) if print > source => {
            let _ = std::fs::remove_dir_all(&target);
            ReviewSeed::Stale
        }
        _ => ReviewSeed::Seeded,
    }
}

/// The oldest modification time of a file in the checkout at `copy`, leaving
/// out `.git` and the build output.
fn oldest_source_time(copy: &Path) -> Option<std::time::SystemTime> {
    let mut oldest: Option<std::time::SystemTime> = None;
    let mut stack = vec![copy.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                if name != ".git" && !(dir == copy && name == "target") {
                    stack.push(entry.path());
                }
            } else if meta.is_file()
                && let Ok(time) = meta.modified()
            {
                oldest = Some(oldest.map_or(time, |old| old.min(time)));
            }
        }
    }
    oldest
}

/// The newest modification time of a cargo fingerprint file under `target`
/// (`<profile>/.fingerprint/<unit>/<file>`, or `<triple>/<profile>/...` for a
/// build run with `--target`).
fn newest_fingerprint_time(target: &Path) -> Option<std::time::SystemTime> {
    let mut newest: Option<std::time::SystemTime> = None;
    let mut stack: Vec<(PathBuf, u32)> = vec![(target.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            let inside = dir
                .ancestors()
                .any(|a| a.file_name().is_some_and(|n| n == ".fingerprint"));
            if meta.is_dir() && (inside || depth < 3) {
                stack.push((path, depth + 1));
            } else if inside
                && meta.is_file()
                && let Ok(time) = meta.modified()
            {
                newest = Some(newest.map_or(time, |new| new.max(time)));
            }
        }
    }
    newest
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
        // The clone is pruned, never the task's own folder: the seed keeps no
        // incremental output and no stale artifact.
        prune_build(&staging);
        let _ = std::fs::remove_dir_all(&seed);
        if std::fs::rename(&staging, &seed).is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
    }
}

/// Deletes what a build folder keeps without a use: every `incremental` folder
/// (cargo's per-session output, which only the task that made it reuses), and
/// within each `deps` folder the artifacts an newer build of the same crate
/// replaced (same name and extension, older modification time). Answers the
/// bytes freed. Artifacts a later build needs are rebuilt, never wrong.
pub fn prune_build(folder: &Path) -> u64 {
    let mut freed = 0;
    prune_walk(folder, 0, &mut freed);
    freed
}

/// How deep below a build folder `incremental` and `deps` can sit
/// (`<triple>/<profile>/deps`).
const PRUNE_DEPTH: u32 = 3;

fn prune_walk(dir: &Path, depth: u32, freed: &mut u64) {
    if depth > PRUNE_DEPTH {
        return;
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        match entry.file_name().to_string_lossy().as_ref() {
            "incremental" => {
                let bytes = crate::janitor::dir_size(&path);
                if std::fs::remove_dir_all(&path).is_ok() {
                    *freed += bytes;
                }
            }
            "deps" => *freed += prune_stale_deps(&path),
            _ => prune_walk(&path, depth + 1, freed),
        }
    }
}

/// Removes, in one `deps` folder, each file that a newer file of the same crate
/// name (the part before the `-<hash>`) and extension replaced.
fn prune_stale_deps(deps: &Path) -> u64 {
    use std::collections::BTreeMap;
    use std::time::SystemTime;

    let mut newest: BTreeMap<(String, String), (SystemTime, PathBuf, u64)> = BTreeMap::new();
    let mut stale: Vec<(PathBuf, u64)> = Vec::new();
    for entry in std::fs::read_dir(deps).into_iter().flatten().flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let file = entry.file_name().to_string_lossy().into_owned();
        let (Some((stem, _)), Some(ext)) = (
            file.rsplit_once('.').and_then(|(s, _)| s.rsplit_once('-')),
            path.extension().map(|e| e.to_string_lossy().into_owned()),
        ) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let key = (stem.to_string(), ext);
        match newest.get(&key) {
            Some((time, ..)) if *time >= modified => stale.push((path, meta.len())),
            Some((_, old, len)) => {
                stale.push((old.clone(), *len));
                newest.insert(key, (modified, path, meta.len()));
            }
            None => {
                newest.insert(key, (modified, path, meta.len()));
            }
        }
    }
    stale
        .into_iter()
        .filter(|(path, _)| std::fs::remove_file(path).is_ok())
        .map(|(_, len)| len)
        .sum()
}

/// Prunes every seed build of `repo_name` ([`prune_build`]) and answers the
/// bytes freed.
pub fn trim_seed(layout: &Layout, repo_name: &str) -> u64 {
    let root = layout.root.join(repo_name).join(SEED_DIR);
    std::fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| prune_build(&entry.path()))
        .sum()
}

/// Frees the build cache of the open run `run` for disk space, in this order,
/// stopping as soon as `enough` says so: the build folders of tasks not in
/// `busy` (oldest first), then the seed's incremental output and stale
/// artifacts. Answers what was freed as `(what, bytes)` lines for the log.
pub fn free_for_space(
    layout: &Layout,
    repo_name: &str,
    run: &str,
    busy: &[String],
    enough: &dyn Fn() -> bool,
) -> Vec<(String, u64)> {
    let mut freed = Vec::new();
    let busy: Vec<String> = busy.iter().map(|task| plain_task(task)).collect();
    let mut dirs: Vec<(std::time::SystemTime, PathBuf)> =
        std::fs::read_dir(run_dir(layout, repo_name, run))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                !busy.iter().any(|task| name == format!("task-{task}"))
            })
            .map(|entry| {
                let time = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                (time, entry.path())
            })
            .collect();
    dirs.sort();
    for (_, dir) in dirs {
        if enough() {
            return freed;
        }
        if let Ok(bytes) = remove_dir(layout, &dir) {
            freed.push((format!("build folder {}", dir.display()), bytes));
        }
    }
    if !enough() {
        let bytes = trim_seed(layout, repo_name);
        freed.push((
            "the seed's incremental output and stale artifacts".to_string(),
            bytes,
        ));
    }
    freed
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
                ("CARGO_INCREMENTAL".to_string(), Some("0".to_string())),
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

    fn touch(path: &Path, bytes: usize, age_secs: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![1u8; bytes]).unwrap();
        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    #[test]
    fn prune_build_drops_incremental_and_stale_artifacts_only() {
        let dir = tempfile::tempdir().unwrap();
        let debug = dir.path().join("debug");
        touch(&debug.join("incremental/s/q.bin"), 1000, 0);
        touch(&debug.join("deps/libfoo-aaa.rlib"), 500, 100);
        touch(&debug.join("deps/libfoo-bbb.rlib"), 500, 0);
        touch(&debug.join("deps/libfoo-bbb.rmeta"), 10, 0);
        touch(&debug.join("deps/libbar-ccc.rlib"), 300, 50);
        let freed = prune_build(dir.path());
        assert_eq!(freed, 1500);
        assert!(!debug.join("incremental").exists());
        assert!(!debug.join("deps/libfoo-aaa.rlib").exists());
        assert!(debug.join("deps/libfoo-bbb.rlib").exists());
        assert!(debug.join("deps/libfoo-bbb.rmeta").exists());
        assert!(debug.join("deps/libbar-ccc.rlib").exists());
    }

    /// A landed task's build is published to the seed without incremental output.
    #[test]
    fn the_seed_a_landed_task_leaves_has_no_incremental_output() {
        let root = tempfile::tempdir().unwrap();
        let layout = layout(root.path());
        let wt = root.path().join("repo").join("r1").join("SHP-1");
        let built = task_dir(&layout, "repo", "r1", "SHP-1").join("cargo_target_dir");
        touch(&built.join("debug/incremental/x"), 4096, 0);
        touch(&built.join("debug/deps/libd-aaa.rlib"), 4096, 0);
        remove_for_worktree(&layout, &wt).unwrap();
        let seed = seed_dir(&layout, "repo", "cargo_target_dir");
        if cfg!(target_os = "macos") {
            assert!(seed.join("debug/deps/libd-aaa.rlib").exists());
        }
        assert!(!seed.join("debug/incremental").exists());
    }

    #[test]
    fn free_for_space_takes_idle_tasks_then_the_seed_and_stops_when_enough() {
        let root = tempfile::tempdir().unwrap();
        let layout = layout(root.path());
        for task in ["SHP-1", "SHP-2", "SHP-3"] {
            let dir = task_dir(&layout, "repo", "r1", task).join("cargo_target_dir");
            touch(&dir.join("a.o"), 2048, 0);
        }
        let seed = seed_dir(&layout, "repo", "cargo_target_dir");
        touch(&seed.join("debug/incremental/x"), 4096, 0);
        let busy = vec!["SHP-2".to_string()];
        // Enough after the first removal: one idle folder goes, the rest stay.
        let gone = std::cell::Cell::new(0);
        let freed = free_for_space(&layout, "repo", "r1", &busy, &|| {
            gone.set(gone.get() + 1);
            gone.get() > 1
        });
        assert_eq!(freed.len(), 1);
        assert!(task_dir(&layout, "repo", "r1", "SHP-2").exists());
        assert!(seed.join("debug/incremental/x").exists());
        // Never enough: every idle folder goes, then the seed is trimmed.
        let freed = free_for_space(&layout, "repo", "r1", &busy, &|| false);
        assert!(task_dir(&layout, "repo", "r1", "SHP-2").exists());
        assert_eq!(freed.len(), 2);
        assert!(!seed.join("debug/incremental").exists());
        assert_eq!(freed.last().map(|f| f.1), Some(4096));
    }
    /// A task build with one fingerprint file stamped `print_age` seconds ago and
    /// a checkout with one source stamped `source_age` seconds ago.
    fn review_fixture(print_age: u64, source_age: u64) -> (tempfile::TempDir, PathBuf, PathBuf) {
        review_fixture_in("debug", print_age, source_age)
    }

    /// [`review_fixture`] with the profile folder at `profile` below the build
    /// folder (`debug`, or `<triple>/debug` for a `--target` build).
    fn review_fixture_in(
        profile: &str,
        print_age: u64,
        source_age: u64,
    ) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let build = dir.path().join("task-build");
        let print = build.join(profile).join(".fingerprint").join("unit-1");
        std::fs::create_dir_all(&print).expect("mkdir");
        std::fs::write(print.join("lib-unit"), "shprd test").expect("write");
        std::fs::write(build.join(profile).join("artifact"), "built").expect("write");
        let ago = |secs: u64| std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
        std::fs::File::options()
            .write(true)
            .open(print.join("lib-unit"))
            .and_then(|f| f.set_modified(ago(print_age)))
            .expect("stamp");
        let copy = dir.path().join("copy");
        std::fs::create_dir_all(copy.join("src")).expect("mkdir");
        std::fs::write(copy.join("src").join("lib.rs"), "// shprd test").expect("write");
        std::fs::File::options()
            .write(true)
            .open(copy.join("src").join("lib.rs"))
            .and_then(|f| f.set_modified(ago(source_age)))
            .expect("stamp");
        (dir, build, copy)
    }

    /// Whether this filesystem clones with `cp -c` (APFS); the seeding tests
    /// have nothing to prove elsewhere.
    fn can_clone(dir: &Path) -> bool {
        let from = dir.join("probe-from");
        std::fs::create_dir_all(&from).expect("mkdir");
        clone_dir(&from, &dir.join("probe-to"))
    }

    #[test]
    fn a_review_copy_is_seeded_from_the_task_build_keeping_file_times() {
        let (dir, build, copy) = review_fixture(3600, 60);
        if !can_clone(dir.path()) {
            return;
        }
        assert_eq!(seed_review_copy(&build, &copy), ReviewSeed::Seeded);
        let seeded = copy.join("target").join("debug");
        assert!(seeded.join("artifact").is_file());
        let kept = std::fs::metadata(seeded.join(".fingerprint/unit-1/lib-unit"))
            .and_then(|m| m.modified())
            .expect("mtime");
        let was = std::fs::metadata(build.join("debug/.fingerprint/unit-1/lib-unit"))
            .and_then(|m| m.modified())
            .expect("mtime");
        assert_eq!(kept, was, "file times are kept");
    }

    #[test]
    fn a_review_copy_with_no_task_build_starts_empty() {
        let (dir, _build, copy) = review_fixture(3600, 60);
        let missing = dir.path().join("nothing-here");
        assert_eq!(seed_review_copy(&missing, &copy), ReviewSeed::Empty);
        assert!(!copy.join("target").exists());
    }

    #[test]
    fn a_clone_with_fingerprints_newer_than_the_checkout_is_dropped() {
        let (dir, build, copy) = review_fixture(10, 3600);
        if !can_clone(dir.path()) {
            return;
        }
        assert_eq!(seed_review_copy(&build, &copy), ReviewSeed::Stale);
        assert!(!copy.join("target").exists(), "the stale clone is removed");
    }

    #[test]
    fn a_triple_layout_clone_with_newer_fingerprints_is_dropped() {
        let (dir, build, copy) = review_fixture_in("aarch64-apple-darwin/debug", 10, 3600);
        if !can_clone(dir.path()) {
            return;
        }
        assert_eq!(seed_review_copy(&build, &copy), ReviewSeed::Stale);
        assert!(!copy.join("target").exists(), "the stale clone is removed");
    }

    #[test]
    fn a_triple_layout_clone_older_than_the_checkout_is_kept() {
        let (dir, build, copy) = review_fixture_in("aarch64-apple-darwin/debug", 3600, 60);
        if !can_clone(dir.path()) {
            return;
        }
        assert_eq!(seed_review_copy(&build, &copy), ReviewSeed::Seeded);
        assert!(
            copy.join("target/aarch64-apple-darwin/debug/artifact")
                .is_file()
        );
    }
}
