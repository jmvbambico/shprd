//! Finding the record one agent wrote in one working directory.
//!
//! Each CLI names its record differently, and only the program's own id says
//! which rule applies. A record that cannot be found is `None`: a missing
//! transcript says nothing about whether a turn was cut off, so the caller
//! leaves the agent alone rather than guessing.
//!
//! The codex sessions live under a date tree, so its record is found by
//! reading each rollout's own `session_meta` line and keeping the newest one
//! whose `cwd` is the directory asked about. Nothing here trusts a file name to
//! name a directory.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use shprd_agents::transcript::Roots;

use super::{Cut, ReadError, claude::cut_claude, codex::cut_codex, pi::cut_pi, sqlite::cut_sqlite};

/// Where a CLI's records live: the roots its own environment resolves.
///
/// A bare home directory is every default under it; [`Roots`] also carries
/// `XDG_DATA_HOME`, `CLAUDE_CONFIG_DIR` and `CODEX_HOME`, which the CLIs honour.
pub trait Where {
    /// The roots these records are looked for under.
    fn roots(&self) -> Roots;
}

impl Where for Path {
    fn roots(&self) -> Roots {
        Roots::at(self)
    }
}

impl Where for PathBuf {
    fn roots(&self) -> Roots {
        Roots::at(self)
    }
}

impl Where for Roots {
    fn roots(&self) -> Roots {
        self.clone()
    }
}

/// The newest record `program` wrote for `cwd`, or `None` when there is none.
pub fn newest_record(program: &str, at: &(impl Where + ?Sized), cwd: &Path) -> Option<PathBuf> {
    let roots = at.roots();
    let home = roots.home.as_path();
    match program {
        "claude" => {
            let slug = shprd_agents::transcript::cwd_slug(
                shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
                cwd,
            );
            newest_with_extension(&roots.claude_dir().join("projects").join(slug), "jsonl")
        }
        "pi" => {
            // The one slug function, with symlinks resolved (NA26): a worktree
            // under `/tmp` is the `/private/tmp` folder pi named.
            let slug = shprd_agents::transcript::cwd_slug(
                shprd_agents::spec::TranscriptFormat::PiJsonl,
                cwd,
            );
            newest_with_extension(
                &home.join(".pi").join("agent").join("sessions").join(slug),
                "jsonl",
            )
        }
        "codex" => {
            let root = roots.codex_dir().join("sessions");
            let mut found: Option<(SystemTime, PathBuf)> = None;
            let wanted = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
            each_file(&root, &mut |path| {
                if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl")
                    || !path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("rollout-"))
                {
                    return;
                }
                // Compared as resolved paths: the rollout names `/private/tmp/x`
                // where the service may hold `/tmp/x`.
                if !codex_cwd(path).is_some_and(|recorded| {
                    recorded == cwd
                        || std::fs::canonicalize(&recorded).is_ok_and(|real| real == wanted)
                }) {
                    return;
                }
                let Ok(modified) = std::fs::metadata(path).and_then(|meta| meta.modified()) else {
                    return;
                };
                if found.as_ref().is_none_or(|(kept, _)| modified >= *kept) {
                    found = Some((modified, path.to_path_buf()));
                }
            });
            found.map(|(_, path)| path)
        }
        "opencode" => {
            let db = roots.data_home.join("opencode").join("opencode.db");
            db.is_file().then_some(db)
        }
        "kilo" => {
            let db = roots.data_home.join("kilo").join("kilo.db");
            db.is_file().then_some(db)
        }
        _ => None,
    }
}

/// The provider cut `program`'s newest record for `cwd` ends on, if any.
///
/// A record that cannot be read is not a cut: the caller must not act on an
/// unreadable transcript, just as it does not act on a missing one.
pub fn cut(program: &str, at: &(impl Where + ?Sized), cwd: &Path) -> Option<Cut> {
    cut_since(program, at, cwd, None)
}

/// [`cut`], ignoring a cut older than `since_ms`, when the caller knows when
/// the agent it asks about started.
///
/// The newest record for a directory may still be an earlier agent's: a
/// service that restarted, a task re-spawned in a kept worktree, or a hand-off
/// back to the same program before the newcomer wrote its own record. A cut
/// that ended that older session is not this agent's.
pub fn cut_since(
    program: &str,
    at: &(impl Where + ?Sized),
    cwd: &Path,
    since_ms: Option<u64>,
) -> Option<Cut> {
    let found = cut_any(program, at, cwd)?;
    match since_ms {
        Some(since) if found.at_ms < since => None,
        _ => Some(found),
    }
}

/// The cut the newest record ends on, whenever it happened.
fn cut_any(program: &str, at: &(impl Where + ?Sized), cwd: &Path) -> Option<Cut> {
    let record = newest_record(program, at, cwd)?;
    let found: Result<Option<Cut>, ReadError> = match program {
        "claude" => cut_claude(&record),
        "codex" => cut_codex(&record),
        "pi" => cut_pi(&record),
        "opencode" | "kilo" => cut_sqlite(&record, cwd),
        _ => return None,
    };
    found.ok().flatten()
}

/// The newest file in `dir` whose extension is `extension`.
fn newest_with_extension(dir: &Path, extension: &str) -> Option<PathBuf> {
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()? {
        // A file that vanished mid-scan (a CLI rotating its record) is one
        // file less, not the end of the lookup.
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some(extension) {
            continue;
        }
        let Ok(modified) = std::fs::metadata(&path).and_then(|meta| meta.modified()) else {
            continue;
        };
        if newest.as_ref().is_none_or(|(kept, _)| modified >= *kept) {
            newest = Some((modified, path));
        }
    }
    newest.map(|(_, path)| path)
}

/// Run `f` over every file under `dir`, depth first.
fn each_file(dir: &Path, f: &mut impl FnMut(&Path)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            each_file(&path, f);
        } else {
            f(&path);
        }
    }
}

/// The working directory a codex rollout's first `session_meta` line names.
///
/// The first line of a rollout never changes, so a read one is remembered by
/// path: a pass over hundreds of rollouts opens only the ones it has not seen.
fn codex_cwd(path: &Path) -> Option<PathBuf> {
    static KNOWN: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, PathBuf>>,
    > = std::sync::OnceLock::new();
    let known = KNOWN.get_or_init(Default::default);
    if let Ok(map) = known.lock()
        && let Some(cwd) = map.get(path)
    {
        return Some(cwd.clone());
    }
    let cwd = read_codex_cwd(path)?;
    if let Ok(mut map) = known.lock() {
        map.insert(path.to_path_buf(), cwd.clone());
    }
    Some(cwd)
}

fn read_codex_cwd(path: &Path) -> Option<PathBuf> {
    let file = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    BufReader::new(file).read_line(&mut line).ok()?;
    let value: serde_json::Value = serde_json::from_str(&line).ok()?;
    let cwd = value.get("payload")?.get("cwd")?.as_str()?;
    Some(PathBuf::from(cwd))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::fs;

    use super::*;

    /// A home with one claude record for `cwd`, holding one rate-limit cut.
    #[test]
    fn finds_and_reads_a_claude_record() {
        let home = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/worktree");
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
            cwd,
        );
        let dir = home.path().join(".claude").join("projects").join(slug);
        fs::create_dir_all(&dir).unwrap();
        let line = r#"{"timestamp":"2026-10-27T06:30:00Z","type":"assistant","isApiErrorMessage":true,"error":"rate_limit","message":{"role":"assistant","content":[{"type":"text","text":"Rate limit reached"}]}}"#;
        fs::write(dir.join("session.jsonl"), line).unwrap();
        let cut = cut("claude", home.path(), cwd).expect("a cut");
        assert_eq!(cut.kind, super::super::ErrorKind::RateLimit);
        assert!(newest_record("elsewhere", home.path(), cwd).is_none());
    }

    /// Codex rollouts for other directories are not this agent's record.
    #[test]
    fn a_codex_record_is_matched_by_its_own_cwd() {
        let home = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/worktree");
        let other = Path::new("/tmp/other");
        let dir = home
            .path()
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("10")
            .join("27");
        fs::create_dir_all(&dir).unwrap();
        let rollout = |recorded: &Path, text: &str| {
            format!(
                "{}\n{}\n",
                serde_json::json!({"type": "session_meta", "payload": {"cwd": recorded}}),
                serde_json::json!({"timestamp": "2026-10-27T06:30:00Z", "type": "event_msg", "payload": {"type": "task_complete", "turn_id": "t1", "error": {"message": text}}})
            )
        };
        fs::write(
            dir.join("rollout-other.jsonl"),
            rollout(other, "usage limit"),
        )
        .unwrap();
        let wanted = dir.join("rollout-wanted.jsonl");
        fs::write(&wanted, rollout(cwd, "rate limit reached")).unwrap();
        let cut = cut("codex", home.path(), cwd).expect("a cut");
        assert_eq!(cut.kind, super::super::ErrorKind::RateLimit);
        assert_eq!(newest_record("codex", home.path(), cwd), Some(wanted));
    }

    /// A10: a cut older than the agent asked about is the earlier session's.
    #[test]
    fn a_cut_from_before_the_agent_started_is_not_its_own() {
        let home = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/worktree");
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
            cwd,
        );
        let dir = home.path().join(".claude").join("projects").join(slug);
        fs::create_dir_all(&dir).unwrap();
        let line = r#"{"timestamp":"2026-10-27T06:30:00Z","type":"assistant","isApiErrorMessage":true,"error":"billing_error","message":{"role":"assistant","content":[{"type":"text","text":"Credit balance is too low"}]}}"#;
        fs::write(dir.join("session.jsonl"), line).unwrap();
        let at = cut("claude", home.path(), cwd).expect("a cut").at_ms;
        assert!(cut_since("claude", home.path(), cwd, Some(at + 1)).is_none());
        assert!(cut_since("claude", home.path(), cwd, Some(at)).is_some());
        assert!(cut_since("claude", home.path(), cwd, None).is_some());
    }

    /// NA10: a CLI that ran with `CLAUDE_CONFIG_DIR` wrote its record there.
    #[test]
    fn claude_config_dir_and_codex_home_are_honoured() {
        let home = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/worktree");
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
            cwd,
        );
        let dir = config.path().join("projects").join(slug);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("s.jsonl"), "{}").unwrap();
        assert!(newest_record("claude", home.path(), cwd).is_none());
        let env = std::collections::BTreeMap::from([
            (String::from("HOME"), home.path().display().to_string()),
            (
                String::from("CLAUDE_CONFIG_DIR"),
                config.path().display().to_string(),
            ),
        ]);
        let roots = Roots::for_launch(&env);
        assert!(newest_record("claude", &roots, cwd).is_some());
    }

    /// NA26: a pi worktree under a symlink (`/tmp` on macOS) is found by its
    /// resolved folder name, and a codex rollout by its resolved cwd.
    #[test]
    fn a_symlinked_worktree_is_found_for_pi_and_codex() {
        let base = tempfile::tempdir().unwrap();
        let real = base.path().join("real");
        fs::create_dir_all(&real).unwrap();
        let link = base.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let home = tempfile::tempdir().unwrap();
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::PiJsonl,
            &real,
        );
        let dir = home
            .path()
            .join(".pi")
            .join("agent")
            .join("sessions")
            .join(slug);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("s.jsonl"), "{}").unwrap();
        assert!(newest_record("pi", home.path(), &link).is_some());

        let sessions = home.path().join(".codex").join("sessions").join("2026");
        fs::create_dir_all(&sessions).unwrap();
        let canonical = fs::canonicalize(&real).unwrap();
        fs::write(
            sessions.join("rollout-a.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({"type": "session_meta", "payload": {"cwd": canonical}})
            ),
        )
        .unwrap();
        assert!(newest_record("codex", home.path(), &link).is_some());
    }
}
