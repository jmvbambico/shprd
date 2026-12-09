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
    match rival_with(&root, state, default_state, own_pid) {
        Some(message) => Err(CliError::Invalid(anyhow!(
            "`shprd {verb}` refused: {message}. \
             Stop it first, or pass --repo with a different repository."
        ))),
        None => Ok(()),
    }
}

/// The one line `tick` prints when the service for this repository is running.
pub const TICK_DEFERRED: &str = "the service for this repository starts and lands tasks";

/// What `tick` does with the guard: `Ok(true)` when a running service already
/// serves this repository (it starts and lands tasks itself, so the tick has
/// nothing to do), `Ok(false)` to go on. A private home that does not hold the
/// repository is still refused.
///
/// # Errors
///
/// [`CliError::Invalid`] for the sandbox refusal.
pub fn check_tick(ctx: &Ctx, home: &Path) -> Result<bool, CliError> {
    let own_home = std::env::var_os("HOME").map(PathBuf::from);
    let default_state = own_home
        .as_deref()
        .map(|own| state_dir(&state_home(own, None)));
    let explicit = EXPLICIT.get().cloned().flatten();
    check_tick_with(
        &ctx.root,
        explicit.as_deref(),
        home,
        own_home.as_deref(),
        &state_dir(&resolve_state_home(home)),
        default_state.as_deref(),
        std::process::id(),
    )
}

/// [`check_tick`] with every input a value, so a test names its own.
pub fn check_tick_with(
    root: &Path,
    explicit: Option<&Path>,
    home: &Path,
    own_home: Option<&Path>,
    state: &Path,
    default_state: Option<&Path>,
    own_pid: u32,
) -> Result<bool, CliError> {
    match check_with(
        root,
        explicit,
        home,
        own_home,
        state,
        default_state,
        "tick",
        own_pid,
    ) {
        Ok(()) => Ok(false),
        Err(err) => {
            if rival_with(&canon(root), state, default_state, own_pid).is_some()
                && sandbox_ok(root, explicit, home, own_home)
            {
                Ok(true)
            } else {
                Err(err)
            }
        }
    }
}

/// Whether the private-home rule lets `root` through.
fn sandbox_ok(root: &Path, explicit: Option<&Path>, home: &Path, own_home: Option<&Path>) -> bool {
    let root = canon(root);
    let private = own_home.is_none_or(|own| canon(own) != canon(home));
    let named = explicit.is_some_and(|path| canon(path) == root);
    !(private && !named && !root.starts_with(canon(home)))
}

/// A live service that already holds `root`, described for a refusal.
fn rival_with(
    root: &Path,
    state: &Path,
    default_state: Option<&Path>,
    own_pid: u32,
) -> Option<String> {
    // The repository's own claim: a service writes `<root>/.shprd/engine.json`
    // when it takes the run on, so a second engine finds the first from the
    // repository alone, whatever state directory or home either was given.
    if let Some(claim) = live_claim(root, own_pid) {
        return Some(format!(
            "another service (pid {}, home {}) is already running and serves {}",
            claim.pid,
            claim.home,
            root.display()
        ));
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
            return Some(format!(
                "another service (pid {}, port {}) is already running and serves {}",
                record.pid,
                record.port,
                root.display()
            ));
        }
    }
    None
}

/// What a service writes in a repository when it takes its run on.
///
/// Information for the refusal message only: the claim itself is the advisory
/// lock on `<root>/.shprd/engine.lock`, which the OS drops when the process
/// ends, however it ends. A pid in a file outlived a crash and, once reused,
/// blocked the service for ever.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Claim {
    pid: u32,
    home: String,
}

/// The claim locks this process holds, by repository root. Kept for the life of
/// the process: closing a file releases its lock.
fn held_claims() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, std::fs::File>> {
    static HELD: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, std::fs::File>>,
    > = std::sync::OnceLock::new();
    HELD.get_or_init(Default::default)
}

/// Records that this process serves the run at `root`: takes the advisory lock
/// `<root>/.shprd/engine.lock` and writes who holds it to `engine.json`.
///
/// A failure to take or write is not the service's failure: the claim is a guard
/// for other engines, and the state directory's lock still holds.
pub fn write_claim(root: &Path, home: &Path) {
    let root = canon(root);
    let Ok(mut held) = held_claims().lock() else {
        return;
    };
    if held.contains_key(&root) {
        return;
    }
    let dir = root.join(".shprd");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("engine.lock"))
    else {
        return;
    };
    if file.try_lock().is_err() {
        return;
    }
    let claim = Claim {
        pid: std::process::id(),
        home: home.display().to_string(),
    };
    if let Ok(text) = serde_json::to_string(&claim) {
        let _ = std::fs::write(dir.join("engine.json"), text);
    }
    held.insert(root, file);
}

/// Gives up this process's claim on `root` (a test's stand-in for a service
/// that stopped; a real one's lock goes with its process).
#[cfg(test)]
fn release_claim(root: &Path) {
    let root = canon(root);
    if let Ok(mut held) = held_claims().lock() {
        held.remove(&root);
    }
    let _ = std::fs::remove_file(root.join(".shprd").join("engine.json"));
    // Dropping the file closes this process's descriptor, but a flock lives as
    // long as any copy of the open file does. Another test thread that forks
    // (`kill -0`, git, ...) holds a copy of every open descriptor until its child
    // execs, so the lock can outlive the drop by a moment. Wait until it is
    // really free, so what the test checks next is not that race.
    let lock = root.join(".shprd").join("engine.lock");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let free = std::fs::File::open(&lock).map(|file| file.try_lock().is_ok());
        if free.unwrap_or(true) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the claim lock on {} was not released",
            root.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The claim another process holds on `root`: its lock is taken. A claim file
/// whose lock is free is a crashed service's and counts for nothing.
fn live_claim(root: &Path, own_pid: u32) -> Option<Claim> {
    // A claim this very process holds is its own, not a rival's.
    if own_pid == std::process::id()
        && held_claims()
            .lock()
            .is_ok_and(|held| held.contains_key(root))
    {
        return None;
    }
    let dir = root.join(".shprd");
    let file = std::fs::File::open(dir.join("engine.lock")).ok()?;
    match file.try_lock() {
        Ok(()) => None,
        Err(std::fs::TryLockError::WouldBlock) => Some(
            std::fs::read_to_string(dir.join("engine.json"))
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_default(),
        ),
        Err(std::fs::TryLockError::Error(_)) => None,
    }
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
        release_claim(&repo);
        record(&state, 999_999_999, &repo);
        assert!(check_with(&repo, None, own, Some(own), &state, None, "tick", 0).is_ok());
    }

    #[test]
    fn tick_defers_to_a_running_service_but_serve_and_watch_refuse() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap_or_else(|e| panic!("{e}"));
        let state = tmp.path().join("state");
        record(&state, std::process::id(), &repo);
        let own = tmp.path();
        let tick = check_tick_with(&repo, None, own, Some(own), &state, None, 0);
        assert!(matches!(tick, Ok(true)), "tick defers");
        for verb in ["serve", "watch"] {
            let refused = check_with(&repo, None, own, Some(own), &state, None, verb, 0);
            let message = refused.err().map(|e| e.to_string()).unwrap_or_default();
            assert!(message.contains("already running"), "{verb}: {message}");
        }
        // No service: the tick goes on.
        let none = tmp.path().join("none");
        assert!(matches!(
            check_tick_with(&repo, None, own, Some(own), &none, None, 0),
            Ok(false)
        ));
        // A private home that does not hold the repository still refuses.
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
        let elsewhere = tmp.path().join("elsewhere");
        assert!(check_tick_with(&repo, None, &home, Some(&elsewhere), &state, None, 0).is_err());
    }

    /// A claim file left by a crashed service names a pid that may since belong
    /// to an unrelated process; with nothing holding the lock it blocks nobody.
    #[test]
    fn a_stale_claim_with_a_reused_pid_does_not_block() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let repo = tmp.path().join("repo");
        let dir = repo.join(".shprd");
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        // pid 1 is always alive: the old `kill -0` test called it a holder.
        std::fs::write(dir.join("engine.json"), r#"{"pid":1,"home":"/h"}"#)
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.join("engine.lock"), "").unwrap_or_else(|e| panic!("{e}"));
        assert!(live_claim(&canon(&repo), 0).is_none());
    }
}
