//! The guard `serve`, `tick` and `watch` pass before they drive a run.
//!
//! A second engine that reaches a run it was not meant for records events the
//! real one then lives with (SHP-116: a private-home `serve` started in a
//! worktree resolved to the real repository and skipped four reviews). Two
//! refusals close that door:
//!
//! 1. another live service already holds the run: a `service.json` in the state
//!    directory the verb would use, or in the default one, names this
//!    repository and a live pid that is not this process;
//! 2. the home is not the default one and the repository is not under it: a
//!    private home is a sandbox, and a repository outside it is somebody's real
//!    one. `--repo` naming a repository under the home is the way through.

use std::path::{Path, PathBuf};

use anyhow::anyhow;
use shprd_server::{ServiceRecord, state_dir, state_home};

use crate::ctx::{CliError, Ctx, resolve_state_home};

/// Refuses to drive `ctx.root` for `verb` when another service holds it, or when
/// `home` is private and the repository is not under it.
///
/// # Errors
///
/// [`CliError::Invalid`] with a plain message naming the other service and the
/// `--repo` to use.
pub fn check(ctx: &Ctx, home: &Path, verb: &str) -> Result<(), CliError> {
    let own_home = std::env::var_os("HOME").map(PathBuf::from);
    let default_state = own_home
        .as_deref()
        .map(|own| state_dir(&state_home(own, None)));
    check_with(
        &ctx.root,
        home,
        own_home.as_deref(),
        &state_dir(&resolve_state_home(home)),
        default_state.as_deref(),
        verb,
        std::process::id(),
    )
}

/// [`check`] with every input a value, so a test names its own.
pub fn check_with(
    root: &Path,
    home: &Path,
    own_home: Option<&Path>,
    state: &Path,
    default_state: Option<&Path>,
    verb: &str,
    own_pid: u32,
) -> Result<(), CliError> {
    let root = canon(root);
    let private = own_home.is_none_or(|own| canon(own) != canon(home));
    if private && !root.starts_with(canon(home)) {
        return Err(CliError::Invalid(anyhow!(
            "`shprd {verb}` refused: the home {} is private and the repository {} is not under it, \
             so this would drive a repository that is not yours to test with. Pass --repo with a \
             repository under that home, or drop --home / SHPRD_HOME to use the real one.",
            home.display(),
            root.display()
        )));
    }
    let mut dirs = vec![state];
    if let Some(default) = default_state
        && canon(default) != canon(state)
    {
        dirs.push(default);
    }
    for dir in dirs {
        if let Some(record) = live_other(dir, own_pid)
            && canon(Path::new(&record.root)) == root
        {
            return Err(CliError::Invalid(anyhow!(
                "`shprd {verb}` refused: another service (pid {}, port {}) already serves {}. \
                 Stop it first, or pass --repo with a different repository.",
                record.pid,
                record.port,
                root.display()
            )));
        }
    }
    Ok(())
}

/// The `service.json` in `dir`, when it names a live process other than this one.
fn live_other(dir: &Path, own_pid: u32) -> Option<ServiceRecord> {
    let text = std::fs::read_to_string(dir.join("service.json")).ok()?;
    let record: ServiceRecord = serde_json::from_str(&text).ok()?;
    if record.root.is_empty() || record.pid == own_pid || !alive(record.pid) {
        return None;
    }
    Some(record)
}

/// Whether `pid` is a running process (`kill -0`).
fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn canon(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(dir: &Path, pid: u32, root: &Path) {
        std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
        let json = format!(
            r#"{{"port":1,"id":"x","pid":{pid},"version":"0","root":"{}"}}"#,
            root.display()
        );
        std::fs::write(dir.join("service.json"), json).unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn a_private_home_refuses_a_repository_outside_it() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (home, real) = (tmp.path().join("home"), tmp.path().join("real"));
        for dir in [&home, &real, &home.join("repo")] {
            std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
        }
        let own = tmp.path().join("own");
        let state = home.join("state");
        let refused = check_with(&real, &home, Some(&own), &state, None, "serve", 1);
        assert!(matches!(refused, Err(CliError::Invalid(_))));
        let allowed = check_with(
            &home.join("repo"),
            &home,
            Some(&own),
            &state,
            None,
            "serve",
            1,
        );
        assert!(allowed.is_ok());
        // The default home is not a sandbox.
        assert!(check_with(&real, &own, Some(&own), &state, None, "serve", 1).is_ok());
    }

    #[test]
    fn a_live_service_on_the_same_run_refuses_a_second() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap_or_else(|e| panic!("{e}"));
        let state = tmp.path().join("state");
        // This test process is the live "other" service, so name a different pid.
        record(&state, std::process::id(), &repo);
        let own = tmp.path();
        let refused = check_with(&repo, own, Some(own), &state, None, "serve", 0);
        let message = refused.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(message.contains("already serves"), "{message}");
        assert!(message.contains("--repo"), "{message}");
        // The service's own pid, or a dead one, is not another service.
        assert!(
            check_with(
                &repo,
                own,
                Some(own),
                &state,
                None,
                "serve",
                std::process::id()
            )
            .is_ok()
        );
        record(&state, 999_999_999, &repo);
        assert!(check_with(&repo, own, Some(own), &state, None, "tick", 0).is_ok());
    }
}
