//! The disk floor: how much free space the worktree root's volume must keep
//! before the service starts another worker.
//!
//! The decisions here are pure (parsing `df`, the card's words, the marker that
//! keeps a hold to one card) so they are tested with a fake reader; the tick
//! wires them to the janitor's cleanup and to the starts.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use shprd_git::janitor::{dir_size, human_size};

/// One gibibyte, the unit `tasks.min_free_gb` counts in.
pub const GIB: u64 = 1024 * 1024 * 1024;

/// Reads the free bytes on the volume holding a path; [`None`] when it cannot
/// be read, which never holds a start.
pub type FreeSpace = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// The real reader: asks `df` about the nearest folder that exists.
pub fn df_free_space() -> FreeSpace {
    Arc::new(|path| {
        let existing = path.ancestors().find(|dir| dir.is_dir())?;
        let out = std::process::Command::new("df")
            .arg("-Pk")
            .arg(existing)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_df(&String::from_utf8_lossy(&out.stdout))
    })
}

/// The available bytes in `df -Pk` output: the fourth column of the last row.
pub fn parse_df(text: &str) -> Option<u64> {
    let row = text.lines().rfind(|line| !line.trim().is_empty())?;
    let kib: u64 = row.split_whitespace().nth(3)?.parse().ok()?;
    kib.checked_mul(1024)
}

/// The file in `state_dir` that says a hold's card has been raised.
pub fn marker(state_dir: &Path) -> PathBuf {
    state_dir.join("disk-held")
}

/// One folder that uses the disk, and whether shprd made it.
struct Holding {
    bytes: u64,
    path: PathBuf,
    own: bool,
}

/// The folders of `dir` that are real folders, never a link.
fn child_dirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()))
        .collect()
}

/// The device a path is on, when it can be told.
fn device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|meta| meta.dev())
}

/// What uses the disk holding `root` (the worktree root, `<home>/.shprd/wt`):
/// the biggest folders first, named with their size and marked when they are not
/// shprd's own.
///
/// It looks where space really goes: shprd's own worktrees, review folders and
/// archive under the state directory, and the system temp folders (an agent's
/// scratch under `/private/tmp/claude-*` is one) when they sit on the same
/// volume. shprd deletes only its own; the others are named so the person can.
pub fn holdings(root: &Path) -> String {
    let temps: Vec<PathBuf> = [
        PathBuf::from("/private/tmp"),
        PathBuf::from("/tmp"),
        std::env::temp_dir(),
    ]
    .into_iter()
    .collect();
    holdings_in(root, &temps)
}

/// [`holdings`] with the temp folders to look in given.
pub fn holdings_in(root: &Path, temps: &[PathBuf]) -> String {
    let mut found: Vec<Holding> = Vec::new();
    let mut seen: std::collections::BTreeSet<PathBuf> = std::collections::BTreeSet::new();
    let mut take = |path: PathBuf, own: bool| {
        let key = path.canonicalize().unwrap_or_else(|_| path.clone());
        if seen.insert(key) {
            found.push(Holding {
                bytes: dir_size(&path),
                path,
                own,
            });
        }
    };
    // Two levels under the worktree root: `<repo>/<run>`.
    for outer in child_dirs(root) {
        for inner in child_dirs(&outer) {
            take(inner, true);
        }
    }
    if let Some(state) = root.parent() {
        // `<reviews>/<repo key>/<run>`, kept and archived.
        for folder in [state.join("reviews"), state.join("archive").join("reviews")] {
            for outer in child_dirs(&folder) {
                for inner in child_dirs(&outer) {
                    take(inner, true);
                }
            }
        }
    }
    let disk = device(root);
    for temp in temps {
        if device(temp) != disk || disk.is_none() {
            continue;
        }
        for outer in child_dirs(temp) {
            let named = outer
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("claude-"));
            if named {
                // An agent's scratch: one folder per task inside.
                for inner in child_dirs(&outer) {
                    take(inner, false);
                }
            } else {
                take(outer, false);
            }
        }
    }
    found.sort_by_key(|entry| std::cmp::Reverse(entry.bytes));
    if found.is_empty() {
        return String::from("nothing it could measure");
    }
    found
        .iter()
        .take(6)
        .map(|entry| {
            format!(
                "{} {}{}",
                entry.path.display(),
                human_size(entry.bytes),
                if entry.own { "" } else { " (not shprd's)" }
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Whether `body` is a disk-floor card's words ([`card_body`]).
pub fn is_card(body: &str) -> bool {
    body.starts_with("Only ") && body.contains(" is free on the disk holding ")
}

/// Whether a command's output says the disk was full: such a failure is the
/// machine's, not the code's, and is retried once space is back.
pub fn is_no_space(output: &str) -> bool {
    let lower = output.to_lowercase();
    lower.contains("no space left on device") || lower.contains("os error 28")
}

/// Waits until `read` reports at least `floor_gb` free under `root`, polling
/// every `every`, for at most `patience`; `sleep` is the wait (a test's is
/// instant). A disk that cannot be read, or a floor of zero, counts as free.
/// Returns whether space is there.
pub fn wait_for_space(
    read: &FreeSpace,
    root: &Path,
    floor_gb: u32,
    patience: std::time::Duration,
    every: std::time::Duration,
    sleep: &dyn Fn(std::time::Duration),
) -> bool {
    let floor = u64::from(floor_gb) * GIB;
    let mut waited = std::time::Duration::ZERO;
    loop {
        match read(root) {
            Some(free) if free < floor => {}
            _ => return true,
        }
        if waited >= patience {
            return false;
        }
        sleep(every);
        waited += every;
    }
}

/// The card's words: how much is free, the floor, and what the root holds.
pub fn card_body(free: u64, floor_gb: u32, root: &Path, holds: &str) -> String {
    format!(
        "Only {} is free on the disk holding {} (the floor is {floor_gb} GB), so shprd started no new workers. Running workers were left alone. The biggest users of that disk are: {holds}. shprd deletes only its own folders; free the others yourself",
        human_size(free),
        root.display(),
    )
}

/// What [`guard`] found: the line to log about what it freed, if anything.
pub type Freed = Option<String>;

/// The disk floor for one start that is not the tick's (`shprd agent spawn`, a
/// coordinator start): below `floor_gb` free under `layout.root`, shprd frees
/// its own build cache first ([`shprd_git::build_cache::free_for_space`]: idle
/// tasks' folders, then the seed's incremental output) and logs what it freed.
/// If the disk is still under the floor the start is refused with a line saying
/// free space and the floor. A floor of zero, or a disk that cannot be read,
/// holds nothing. `busy` are the tasks building now, whose folders stay.
pub fn guard(
    read: &FreeSpace,
    layout: &shprd_git::worktree::Layout,
    repo_name: &str,
    run: Option<&str>,
    busy: &[String],
    floor_gb: u32,
) -> Result<Freed, String> {
    let floor = u64::from(floor_gb) * GIB;
    let free = match read(&layout.root) {
        Some(free) if floor > 0 && free < floor => free,
        _ => return Ok(None),
    };
    let freed = match run {
        Some(run) => shprd_git::build_cache::free_for_space(layout, repo_name, run, busy, &|| {
            read(&layout.root).is_none_or(|now| now >= floor)
        }),
        None => vec![(
            String::from("the seed's incremental output and stale artifacts"),
            shprd_git::build_cache::trim_seed(layout, repo_name),
        )],
    };
    let line = (!freed.is_empty()).then(|| {
        let parts: Vec<String> = freed
            .iter()
            .map(|(what, bytes)| format!("{what} ({})", human_size(*bytes)))
            .collect();
        format!(
            "disk under the {floor_gb} GB floor ({} free): shprd freed its own build cache first: {}",
            human_size(free),
            parts.join("; ")
        )
    });
    match read(&layout.root) {
        Some(now) if now < floor => Err(format!(
            "only {} is free on the disk holding {} and the floor is {floor_gb} GB, so nothing was started{}",
            human_size(now),
            layout.root.display(),
            line.map(|l| format!(" ({l})")).unwrap_or_default()
        )),
        _ => Ok(line),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn layout(root: &Path) -> shprd_git::worktree::Layout {
        shprd_git::worktree::Layout {
            root: root.to_path_buf(),
            namespace: "shprd/".into(),
            pattern: None,
            repo: None,
        }
    }

    #[test]
    fn holdings_name_the_biggest_users_including_ones_outside_shprd() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".shprd").join("wt");
        let small = root.join("repo").join("r1");
        std::fs::create_dir_all(&small).unwrap();
        std::fs::write(small.join("a"), vec![0u8; 10]).unwrap();
        let review = home
            .path()
            .join(".shprd")
            .join("reviews")
            .join("key")
            .join("r0");
        std::fs::create_dir_all(&review).unwrap();
        std::fs::write(review.join("a"), vec![0u8; 5000]).unwrap();
        let temp = home.path().join("tmp");
        let scratch = temp.join("claude-501").join("SHP-9");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("big"), vec![0u8; 90_000]).unwrap();
        let text = holdings_in(&root, std::slice::from_ref(&temp));
        let scratch_at = text.find("SHP-9").unwrap_or_else(|| panic!("{text}"));
        let review_at = text.find("r0").unwrap_or_else(|| panic!("{text}"));
        let run_at = text.find("r1").unwrap_or_else(|| panic!("{text}"));
        // Biggest first, and what is not shprd's is marked.
        assert!(scratch_at < review_at && review_at < run_at, "{text}");
        assert!(
            text.contains("SHP-9 87.9 KB (not shprd's)") || text.contains("(not shprd's)"),
            "{text}"
        );
        assert!(!text.contains("r0 4.9 KB (not"), "{text}");
        let card = card_body(GIB, 5, &root, &text);
        assert!(
            card.contains("SHP-9") && card.contains("deletes only its own"),
            "{card}"
        );
        assert!(is_card(&card));
    }

    #[test]
    fn guard_frees_own_cache_then_refuses_with_free_and_floor() {
        let root = tempfile::tempdir().unwrap();
        let layout = layout(root.path());
        let dir = shprd_git::build_cache::run_dir(&layout, "repo", "r1")
            .join("task-SHP-1")
            .join("cargo_target_dir");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.o"), vec![0u8; 4096]).unwrap();
        // The disk never recovers: refused, with free space and the floor, and
        // the idle task's folder was freed first.
        let low: FreeSpace = Arc::new(|_| Some(GIB));
        let err = guard(&low, &layout, "repo", Some("r1"), &[], 5).unwrap_err();
        assert!(err.contains("1.0 GB") || err.contains("GB"), "{err}");
        assert!(err.contains("floor is 5 GB"), "{err}");
        assert!(err.contains("freed its own build cache"), "{err}");
        assert!(!dir.exists());
    }

    #[test]
    fn guard_passes_when_freeing_brings_space_back_and_logs_it() {
        let root = tempfile::tempdir().unwrap();
        let layout = layout(root.path());
        let dir = shprd_git::build_cache::run_dir(&layout, "repo", "r1")
            .join("task-SHP-1")
            .join("cargo_target_dir");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.o"), vec![0u8; 4096]).unwrap();
        let probe = dir.clone();
        let read: FreeSpace = Arc::new(move |_| Some(if probe.exists() { GIB } else { 50 * GIB }));
        let line = guard(&read, &layout, "repo", Some("r1"), &[], 5).unwrap();
        assert!(line.unwrap().contains("build folder"));
    }

    #[test]
    fn guard_keeps_busy_tasks_and_holds_nothing_above_the_floor_or_with_no_floor() {
        let root = tempfile::tempdir().unwrap();
        let layout = layout(root.path());
        let dir = shprd_git::build_cache::run_dir(&layout, "repo", "r1").join("task-SHP-1");
        std::fs::create_dir_all(&dir).unwrap();
        let calls = Arc::new(AtomicU64::new(0));
        let seen = calls.clone();
        let low: FreeSpace = Arc::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Some(GIB)
        });
        assert!(guard(&low, &layout, "repo", Some("r1"), &["SHP-1".into()], 5).is_err());
        assert!(dir.exists());
        let plenty: FreeSpace = Arc::new(|_| Some(100 * GIB));
        assert_eq!(
            guard(&plenty, &layout, "repo", Some("r1"), &[], 5),
            Ok(None)
        );
        assert_eq!(guard(&low, &layout, "repo", Some("r1"), &[], 0), Ok(None));
        let unreadable: FreeSpace = Arc::new(|_| None);
        assert_eq!(guard(&unreadable, &layout, "repo", None, &[], 5), Ok(None));
    }
}
