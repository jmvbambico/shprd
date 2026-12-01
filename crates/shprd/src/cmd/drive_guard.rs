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

static EXPLICIT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

/// Records the repository the command line named (`--repo`, else
/// `$SHPRD_REPO`), once, at the wiring edge. A root found from the working
/// directory is not one: that is how a worktree reaches the real repository.
pub fn set_explicit(explicit: Option<&Path>) {
    let named = explicit.map(Path::to_path_buf).or_else(|| {
        std::env::var_os("SHPRD_REPO")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });
    let _ = EXPLICIT.set(named);
}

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
    let explicit = EXPLICIT.get().cloned().flatten();
    check_with(
        &ctx.root,
        explicit.as_deref(),
        home,
        own_home.as_deref(),
        &state_dir(&resolve_state_home(home)),
        default_state.as_deref(),
        verb,
        std::process::id(),
    )
}

/// Refuses only the claim half: a registered folder is the service's own
/// business, but a run another live service holds is not taken over.
pub fn check_claim(ctx: &Ctx, verb: &str) -> Result<(), CliError> {
    let root = canon(&ctx.root);
    match live_claim(&root, std::process::id()) {
        Some(claim) => Err(CliError::Invalid(anyhow!(
            "`shprd {verb}` refused: another service (pid {}, home {}) is already running and serves {}. \
             Stop it first, or pass --repo with a different repository.",
            claim.pid,
            claim.home,
            root.display()
        ))),
        None => Ok(()),
    }
}

/// [`check`] with every input a value, so a test names its own.
#[allow(clippy::too_many_arguments)]
pub fn check_with(
    root: &Path,
    explicit: Option<&Path>,
    home: &Path,
    own_home: Option<&Path>,
    state: &Path,
    default_state: Option<&Path>,
    verb: &str,
    own_pid: u32,
) -> Result<(), CliError> {
    let root = canon(root);
    let private = own_home.is_none_or(|own| canon(own) != canon(home));
    // A named repository is trusted as the person's choice, unless naming it
    // led somewhere else (a linked worktree resolves to its main repository).
    let named = explicit.is_some_and(|path| canon(path) == root);
    if private && !named && !root.starts_with(canon(home)) {
        return Err(CliError::Invalid(anyhow!(
            "`shprd {verb}` refused: the home {} is private and the repository {} was found from the working directory and is \
             not under it, so this would drive a repository that is not yours to test with. \
             Pass --repo with a repository under that home, or drop --home / SHPRD_HOME to use \
             the real one.",
            home.display(),
            root.display()
        )));
    }
    // The repository's own claim: a service writes `<root>/.shprd/engine.json`
    // when it takes the run on, so a second engine finds the first from the
    // repository alone, whatever state directory or home either was given.
    if let Some(claim) = live_claim(&root, own_pid) {
        return Err(CliError::Invalid(anyhow!(
            "`shprd {verb}` refused: another service (pid {}, home {}) is already running and serves {}. \
             Stop it first, or pass --repo with a different repository.",
            claim.pid,
            claim.home,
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
                "`shprd {verb}` refused: another service (pid {}, port {}) is already running and serves {}. \
                 Stop it first, or pass --repo with a different repository.",
                record.pid,
                record.port,
                root.display()
            )));
        }
    }
    Ok(())
}

/// What a service writes in a repository when it takes its run on.
#[derive(serde::Serialize, serde::Deserialize)]
struct Claim {
    pid: u32,
    home: String,
}

/// Records that this process serves the run at `root` (`<root>/.shprd/engine.json`).
///
/// A failure to write is not the service's failure: the claim is a guard for
/// other engines, and the state directory's lock still holds.
pub fn write_claim(root: &Path, home: &Path) {
    let claim = Claim {
        pid: std::process::id(),
        home: home.display().to_string(),
    };
    let dir = root.join(".shprd");
    if std::fs::create_dir_all(&dir).is_ok()
        && let Ok(text) = serde_json::to_string(&claim)
    {
        let _ = std::fs::write(dir.join("engine.json"), text);
    }
}

fn live_claim(root: &Path, own_pid: u32) -> Option<Claim> {
    let text = std::fs::read_to_string(root.join(".shprd").join("engine.json")).ok()?;
    let claim: Claim = serde_json::from_str(&text).ok()?;
    (claim.pid != own_pid && alive(claim.pid)).then_some(claim)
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
        let refused = check_with(&real, None, &home, Some(&own), &state, None, "serve", 1);
        assert!(matches!(refused, Err(CliError::Invalid(_))));
        let allowed = check_with(
            &home.join("repo"),
            None,
            &home,
            Some(&own),
            &state,
            None,
            "serve",
            1,
        );
        assert!(allowed.is_ok());
        // A named repository outside the home is the person's choice...
        assert!(
            check_with(
                &real,
                Some(&real),
                &home,
                Some(&own),
                &state,
                None,
                "serve",
                1
            )
            .is_ok()
        );
        // ...unless naming it led to a different root (a worktree's main repo).
        assert!(
            check_with(
                &real,
                Some(&home.join("repo")),
                &home,
                Some(&own),
                &state,
                None,
                "serve",
                1
            )
            .is_err()
        );
        // The default home is not a sandbox.
        assert!(check_with(&real, None, &own, Some(&own), &state, None, "serve", 1).is_ok());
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
        let refused = check_with(&repo, None, own, Some(own), &state, None, "serve", 0);
        let message = refused.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(message.contains("already running"), "{message}");
        assert!(message.contains("--repo"), "{message}");
        // The service's own pid, or a dead one, is not another service.
        assert!(
            check_with(
                &repo,
                None,
                own,
                Some(own),
                &state,
                None,
                "serve",
                std::process::id()
            )
            .is_ok()
        );
        // The repository's own claim names the holder with no state directory.
        let other_state = tmp.path().join("elsewhere");
        write_claim(&repo, own);
        let refused = check_with(&repo, None, own, Some(own), &other_state, None, "tick", 0);
        assert!(refused.is_err());
        assert!(
            check_with(
                &repo,
                None,
                own,
                Some(own),
                &other_state,
                None,
                "tick",
                std::process::id()
            )
            .is_ok()
        );
        std::fs::remove_file(repo.join(".shprd").join("engine.json"))
            .unwrap_or_else(|e| panic!("{e}"));
        record(&state, 999_999_999, &repo);
        assert!(check_with(&repo, None, own, Some(own), &state, None, "tick", 0).is_ok());
    }
}
