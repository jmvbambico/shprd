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
            each_codex_file(&root, today(), &mut |path| {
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
        "antigravity" => shprd_agents::transcript::antigravity_record(
            &home.join(".gemini").join("antigravity-cli"),
            cwd,
        ),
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

/// The cut of the session a terminal that started at `started_ms` runs, not of
/// whichever record in the folder is newest.
///
/// A second session opened in the same folder after the terminal started writes
/// a newer record, but it began later: the terminal's own session is the
/// earliest one that began at or after the terminal's start. Where a program
/// keeps one file per session (claude) that is the record read; any other
/// program, or no start time, reads the newest record as [`cut`] does.
pub fn cut_of_session(
    program: &str,
    at: &(impl Where + ?Sized),
    cwd: &Path,
    started_ms: Option<u64>,
) -> Option<Cut> {
    let Some(started) = started_ms.filter(|_| program == "claude") else {
        return cut_since(program, at, cwd, started_ms);
    };
    let roots = at.roots();
    let slug =
        shprd_agents::transcript::cwd_slug(shprd_agents::spec::TranscriptFormat::ClaudeJsonl, cwd);
    let dir = roots.claude_dir().join("projects").join(slug);
    let mut own: Option<(u64, PathBuf)> = None;
    for entry in std::fs::read_dir(&dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(began) = session_began_ms(&path) else {
            continue;
        };
        if began >= started && own.as_ref().is_none_or(|(kept, _)| began < *kept) {
            own = Some((began, path));
        }
    }
    let (_, record) = own?;
    cut_claude(&record).ok().flatten()
}

/// When a claude record's session began: its first stamped line.
fn session_began_ms(path: &Path) -> Option<u64> {
    let file = std::fs::File::open(path).ok()?;
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .take(50)
        .find_map(|line| {
            let value: serde_json::Value = serde_json::from_str(&line).ok()?;
            super::parse_rfc3339_ms(value.get("timestamp")?.as_str()?)
        })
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

/// How many days back a codex session folder is still looked at.
///
/// A worker's rollout is written the day it runs, so the walk of
/// `~/.codex/sessions` skips the folders of older days instead of listing every
/// one on every pass (A19).
const CODEX_DAYS: i64 = 14;

/// Days since 1970-01-01 of the civil date `year-month-day`.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Today, in days since the epoch (UTC).
fn today() -> i64 {
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    i64::try_from(secs / 86_400).unwrap_or(0)
}

/// [`each_file`] over a codex `sessions/YYYY/MM/DD` tree, without the day
/// folders older than [`CODEX_DAYS`] before `today`. A folder whose names are
/// not a date is walked whole.
fn each_codex_file(root: &Path, today: i64, f: &mut impl FnMut(&Path)) {
    let number = |path: &Path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.parse::<i64>().ok())
    };
    let subdirs = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|entries| entries.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    };
    for year in subdirs(root) {
        let (Some(y), true) = (number(&year), year.is_dir()) else {
            if year.is_dir() {
                each_file(&year, f);
            } else {
                f(&year);
            }
            continue;
        };
        for month in subdirs(&year) {
            let (Some(m), true) = (number(&month), month.is_dir()) else {
                if month.is_dir() {
                    each_file(&month, f);
                } else {
                    f(&month);
                }
                continue;
            };
            for day in subdirs(&month) {
                match number(&day) {
                    Some(d) if day.is_dir() => {
                        if today - days_from_civil(y, m, d) <= CODEX_DAYS {
                            each_file(&day, f);
                        }
                    }
                    _ if day.is_dir() => each_file(&day, f),
                    _ => f(&day),
                }
            }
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

    /// `YYYY/MM/DD` for the day `ago` days before today (UTC).
    fn today_dirs(ago: i64) -> PathBuf {
        let z = today() - ago + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        PathBuf::from(format!("{year:04}"))
            .join(format!("{month:02}"))
            .join(format!("{day:02}"))
    }

    /// A19: the walk of codex's sessions skips day folders older than the window.
    #[test]
    fn a_codex_walk_skips_old_day_folders() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("sessions");
        let recent = root.join(today_dirs(1));
        let old = root.join(today_dirs(CODEX_DAYS + 5));
        fs::create_dir_all(&recent).unwrap();
        fs::create_dir_all(&old).unwrap();
        fs::write(recent.join("rollout-new.jsonl"), "x").unwrap();
        fs::write(old.join("rollout-old.jsonl"), "x").unwrap();
        let mut seen = Vec::new();
        each_codex_file(&root, today(), &mut |path| seen.push(path.to_path_buf()));
        assert_eq!(seen, vec![recent.join("rollout-new.jsonl")]);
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
            .join(today_dirs(0));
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

    /// Antigravity keeps no folder a directory: `cache/last_conversations.json`
    /// names the conversation, and the record is its `brain/<id>` transcript.
    #[test]
    fn antigravity_record_is_found_through_its_conversation_map() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".gemini").join("antigravity-cli");
        let logs = root
            .join("brain")
            .join("conv-1")
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("transcript.jsonl"), "{}\n").unwrap();
        fs::create_dir_all(root.join("cache")).unwrap();
        fs::write(
            root.join("cache").join("last_conversations.json"),
            r#"{"/work/repo": "conv-1"}"#,
        )
        .unwrap();
        let found = newest_record("antigravity", home.path(), Path::new("/work/repo")).unwrap();
        assert_eq!(found, logs.join("transcript.jsonl"));
        assert!(newest_record("antigravity", home.path(), Path::new("/work/other")).is_none());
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
