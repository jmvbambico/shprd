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

/// What the worktree root holds: its largest folders, biggest first.
pub fn holdings(root: &Path) -> String {
    let mut found: Vec<(u64, String)> = Vec::new();
    for outer in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let path = outer.path();
        if !path.is_dir() {
            continue;
        }
        for inner in std::fs::read_dir(&path).into_iter().flatten().flatten() {
            let inner = inner.path();
            if inner.is_dir() {
                found.push((dir_size(&inner), inner.display().to_string()));
            }
        }
    }
    found.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    if found.is_empty() {
        return String::from("nothing shprd made");
    }
    found
        .iter()
        .take(5)
        .map(|(bytes, path)| format!("{path} {}", human_size(*bytes)))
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
        "Only {} is free on the disk holding {} (the floor is {floor_gb} GB), so shprd started no new workers. Running workers were left alone. It holds: {holds}",
        human_size(free),
        root.display(),
    )
}
