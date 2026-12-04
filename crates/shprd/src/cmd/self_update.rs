//! `shprd self-update run`: the helper that applies an accepted change to shprd.
//!
//! The service starts this (detached, so it outlives the service it restarts)
//! when a task lands and `tasks.self_update` is on. It is hidden: nobody types
//! it. All the sequencing is `shprd_server::self_update::Pipeline`'s; this file
//! is the machine's half of it ([`Machine`]): git, the build, the file swap, the
//! desktop install, the pid-recorded stop and the health check.
//!
//! Every path is an explicit argument and none has a default, so a missing one is
//! a usage error rather than the person's real install. This module reads no
//! settings and resolves no home of its own; the one environment variable it
//! reads are `CARGO_HOME`, `RUSTUP_HOME` and `HOME`, to find the pinned
//! toolchain's `cargo`, at the edge.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use shprd_core::event::{Actor, EventKind};
use shprd_git::git::Git;
use shprd_server::ServiceRecord;
use shprd_server::self_update::{Dirs, Job, Outcome, Pipeline, Steps};

use crate::cli::SelfUpdateArgs;
use crate::ctx::{CliError, Ctx};

/// The kept herdr-core terminal the service runs in; the window's footer uses
/// the same name (`SERVICE_TERMINAL` in `host/herdr-desktop/mods/lib/client.js`).
const SERVICE_TERMINAL: &str = "shprd-service";

/// The file in the state directory that says a self-update is replacing the
/// service; the footer does not start one while it is fresh.
const RESTARTING: &str = "restarting";

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The longest the release build may run before it is killed. The helper holds
/// the machine-wide update lock while it builds, so a build that hangs would
/// block every repository's update for ever (NS31).
const BUILD_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Runs the build command in `wt`, killing it and its children after `timeout`.
fn run_build(
    program: &str,
    rest: &[String],
    wt: &Path,
    target: &Path,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    shprd_core::spawn::output_timeout(
        Command::new(program)
            .args(rest)
            .current_dir(wt)
            .env("CARGO_TARGET_DIR", target),
        timeout,
    )
    .map_err(|err| {
        if err.kind() == std::io::ErrorKind::TimedOut {
            format!("the build was stopped: {err}")
        } else {
            format!("{program}: {err}")
        }
    })
}

/// Puts the previous binary back over the live one in one rename, so the live
/// path never has a moment with no binary behind it (NS31). `prev` is a hard
/// link of what ran before the swap, so nothing is lost by replacing the live
/// file.
fn put_previous_back(live: &Path, prev: &Path) -> Result<(), String> {
    fs::rename(prev, live).map_err(|err| format!("{}: {err}", live.display()))
}

/// How long one `hc` call of the restart may run before it is killed.
const HC_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the old service has to exit after it is asked to, once no pass is
/// in flight. A shutdown ends long polls at once, so what is left is closing
/// sockets and the tunnel.
const STOP_WAIT: Duration = Duration::from_secs(60);

/// The longest the helper waits for a pass in flight, before the signal and
/// after it. A pass may be in a landing that waits on a push or on `gh`, and
/// killing it there leaves a merge unrecorded, so a pass is never judged by its
/// age: it counts while the service that wrote the marker is alive. This bound
/// is only a last guard against a pass that hangs for ever.
const PASS_WAIT: Duration = Duration::from_secs(2 * 60 * 60);

/// Whether a service pass is running, by the marker files it keeps in the state
/// directory. A marker holds its service's pid, and counts while that process is
/// alive; one left by a service that died says nothing.
fn pass_in_flight(state_dir: &Path) -> bool {
    // A registered repository's service keeps its markers in its own folder
    // under `repos/` (the pass marker and the API work marker both), so those
    // folders are read as well as the shared one (MS8).
    let mut dirs = vec![state_dir.to_path_buf()];
    if let Ok(repos) = fs::read_dir(state_dir.join("repos")) {
        dirs.extend(repos.flatten().map(|entry| entry.path()));
    }
    dirs.iter().any(|dir| marker_alive_in(dir))
}

/// Whether `dir` holds a marker file whose service is still alive.
fn marker_alive_in(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with(shprd_server::tick::PASS_MARKER_PREFIX)
            && fs::read_to_string(entry.path())
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
                .is_some_and(|pid| pid > 1 && alive(pid))
    })
}

/// Runs the pipeline for one repository and prints one line per pass.
pub fn run(args: &SelfUpdateArgs) -> Result<(), CliError> {
    let machine = Machine::new(args);
    let dirs = Dirs::at(&args.work_dir);
    let repo = args.repo.to_string_lossy().into_owned();
    let outcomes = Pipeline {
        dirs: &dirs,
        steps: &machine,
        repo: &repo,
    }
    .run();
    let mut failed = None;
    for outcome in &outcomes {
        println!("{}", describe(outcome));
        if let Outcome::Stuck(why) = outcome {
            failed = Some(why.clone());
        }
    }
    // The pipeline raised its cards while it ran, so a settle recorded now is
    // newer than all of them: only a run whose last word was a success may
    // settle, or a failure after the success would be hidden with the rest.
    let last_ok = outcomes.iter().rev().find_map(|outcome| match outcome {
        Outcome::Updated { version, .. } => Some(Some(version)),
        Outcome::BuildFailed(_) | Outcome::RolledBack(_) | Outcome::Stuck(_) => Some(None),
        _ => None,
    });
    if let Some(Some(version)) = last_ok {
        machine.settle(version);
    }
    match failed {
        Some(why) => Err(CliError::other(anyhow!("self-update is stuck: {why}"))),
        None => Ok(()),
    }
}

/// One plain line for an outcome.
fn describe(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Busy => "another update is running; it will see this change".into(),
        Outcome::UpToDate => "shprd is already built from the accepted change".into(),
        Outcome::NoCodeChange => "the accepted change touches nothing shprd is built from".into(),
        Outcome::Unknown(why) => format!("could not tell what to build: {why}"),
        Outcome::BackedOff => {
            "the last update failed and nothing it builds from changed since; not trying again"
                .into()
        }
        Outcome::Deferred => {
            "the last update was under ten minutes ago; the next landing will apply this one".into()
        }
        Outcome::BuildFailed(why) => format!("the build failed; nothing changed: {why}"),
        Outcome::Updated { head, version } => format!("updated to {version} at {head}"),
        Outcome::RolledBack(why) => format!("rolled back to the previous shprd: {why}"),
        Outcome::Stuck(why) => format!("stuck: {why}"),
    }
}

/// The detached start of the helper for `job`, as the service runs it.
///
/// `install_path` is the running binary's own file, captured once at start.
/// It refuses a binary inside a cargo `target/` folder: that is a developer's
/// build, and swapping it would rewrite their build output.
pub fn spawn_for(
    install_path: &Path,
    home: &Path,
    state_dir: &Path,
    job: &Job,
) -> Result<(), String> {
    use std::os::unix::process::CommandExt;

    if install_path
        .components()
        .any(|part| part.as_os_str() == "target")
    {
        return Err(format!(
            "{} is a build output, not an install, so it is not updated",
            install_path.display()
        ));
    }
    let dirs = Dirs::under_home(home);
    fs::create_dir_all(dirs.root()).map_err(|err| err.to_string())?;
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dirs.root().join("helper.log"))
        .map_err(|err| err.to_string())?;
    let err_log = log.try_clone().map_err(|err| err.to_string())?;
    let mut command = Command::new(install_path);
    command
        .args(["self-update", "run", "--work-dir"])
        .arg(dirs.root())
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--repo")
        .arg(&job.repo)
        .args(["--base", &job.base])
        .arg("--install-path")
        .arg(install_path)
        .arg("--home-dir")
        .arg(home);
    if job.local {
        command.arg("--local");
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(err_log))
        // Its own process group, so the service's stop (and the supervisor that
        // restarts it) does not take the helper with it.
        .process_group(0)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("{}: {err}", install_path.display()))
}

/// The machine, as the pipeline drives it.
struct Machine<'a> {
    args: &'a SelfUpdateArgs,
    /// The id of the service that was running before the restart, so the health
    /// check knows the answer comes from a new one.
    old_id: RefCell<Option<String>>,
}

impl<'a> Machine<'a> {
    fn new(args: &'a SelfUpdateArgs) -> Self {
        Self {
            args,
            old_id: RefCell::new(None),
        }
    }

    /// Records that an update succeeded, which settles every failed update's
    /// card raised before it (they leave the chat and the board). It is an
    /// engine escalation of its own that draws no card; a failure after it
    /// stays open.
    fn settle(&self, version: &str) {
        // The log is this repository's own, so only its failures are settled;
        // with none open there is nothing to record.
        let ctx = Ctx::new(self.args.repo.clone(), Actor::Engine, true, true)
            .with_home(Some(self.args.home_dir.clone()));
        match ctx.state() {
            Ok(state)
                if shprd_core::gate::has_open_update_failure(
                    &state,
                    &self.args.repo.to_string_lossy(),
                ) => {}
            _ => return,
        }
        self.escalate(
            &shprd_core::gate::update_settled_body(version),
            "nothing needs doing; shprd is up to date",
        );
    }

    fn work(&self) -> &Path {
        &self.args.work_dir
    }

    fn worktree(&self) -> PathBuf {
        self.work().join("wt")
    }

    fn target(&self) -> PathBuf {
        self.work().join("target")
    }

    fn sibling(&self, suffix: &str) -> PathBuf {
        let mut name = self
            .args
            .install_path
            .file_name()
            .map(|name| name.to_os_string())
            .unwrap_or_default();
        name.push(suffix);
        self.args.install_path.with_file_name(name)
    }

    fn record(&self) -> Option<ServiceRecord> {
        let text = fs::read_to_string(self.args.state_dir.join("service.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn repo_git(&self) -> Git {
        Git::new(&self.args.repo)
    }

    /// Removes the build worktree, if there is one.
    fn clear_worktree(&self) {
        let wt = self.worktree();
        if wt.exists() {
            let _ = self
                .repo_git()
                .run(&["worktree", "remove", "--force", &wt.to_string_lossy()]);
            let _ = fs::remove_dir_all(&wt);
        }
        let _ = self.repo_git().run(&["worktree", "prune"]);
    }

    /// The command that builds shprd: the override the caller gave, else a
    /// `cargo` that honours `rust-toolchain.toml` (see [`find_cargo`]; never
    /// whichever `cargo` is first on `PATH`: Homebrew's ignores the pin).
    fn build_command(&self) -> Result<Vec<String>, String> {
        if !self.args.build.is_empty() {
            return Ok(self.args.build.clone());
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let places = CargoPlaces {
            cargo_home: std::env::var_os("CARGO_HOME")
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|home| home.join(".cargo"))),
            rustup_home: std::env::var_os("RUSTUP_HOME")
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|home| home.join(".rustup"))),
            repo: self.args.repo.clone(),
        };
        let program = find_cargo(&places, &rustup_which_cargo)?;
        Ok(vec![
            program.to_string_lossy().into_owned(),
            "build".into(),
            "--release".into(),
            "-p".into(),
            "shprd".into(),
        ])
    }
}

/// Where to look for a pinned-toolchain `cargo`, read from the environment at
/// the edge so [`find_cargo`] stays testable.
struct CargoPlaces {
    /// `$CARGO_HOME`, else `~/.cargo`.
    cargo_home: Option<PathBuf>,
    /// `$RUSTUP_HOME`, else `~/.rustup`.
    rustup_home: Option<PathBuf>,
    /// The repository, whose `rust-toolchain.toml` names the toolchain.
    repo: PathBuf,
}

/// Asks `rustup which cargo` (rustup from `PATH`) in `repo`; `None` when rustup
/// is missing, fails, or names a file that is not there.
fn rustup_which_cargo(repo: &Path) -> Option<PathBuf> {
    let output = Command::new("rustup")
        .args(["which", "cargo"])
        .current_dir(repo)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let path = PathBuf::from(text.trim());
    (!text.trim().is_empty() && path.is_file()).then_some(path)
}

/// The channel named in the repository's `rust-toolchain.toml`, if any.
fn pinned_channel(repo: &Path) -> Option<String> {
    let text = fs::read_to_string(repo.join("rust-toolchain.toml")).ok()?;
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "channel").then(|| value.trim().trim_matches(['"', '\'']).to_string())
    })
}

/// A `cargo` that honours `rust-toolchain.toml`, in order: `$CARGO_HOME/bin/cargo`
/// when it resolves to a real file (a dangling link does not); else what
/// `rustup which cargo` says in the repo; else the pinned toolchain's own
/// `$RUSTUP_HOME/toolchains/<channel>-<host>/bin/cargo`. When none is found the
/// error names each place that was looked at.
fn find_cargo(
    places: &CargoPlaces,
    rustup_which: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Result<PathBuf, String> {
    let mut looked = Vec::new();
    if let Some(home) = &places.cargo_home {
        let path = home.join("bin").join("cargo");
        if path.is_file() {
            return Ok(path);
        }
        looked.push(format!("{} (missing or a broken link)", path.display()));
    } else {
        looked.push("the cargo folder (CARGO_HOME and HOME are not set)".to_string());
    }
    if let Some(path) = rustup_which(&places.repo) {
        return Ok(path);
    }
    looked.push("what `rustup which cargo` says (rustup is missing or has no answer)".to_string());
    match (pinned_channel(&places.repo), places.rustup_home.as_ref()) {
        (Some(channel), Some(rustup_home)) => {
            let toolchains = rustup_home.join("toolchains");
            let prefix = format!("{channel}-");
            let mut found: Vec<PathBuf> = fs::read_dir(&toolchains)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
                .map(|entry| entry.path().join("bin").join("cargo"))
                .filter(|path| path.is_file())
                .collect();
            found.sort();
            if let Some(path) = found.into_iter().next() {
                return Ok(path);
            }
            looked.push(format!(
                "the {channel} toolchain folder under {}",
                toolchains.display()
            ));
        }
        (None, _) => looked.push(
            "the toolchain named in rust-toolchain.toml (the file or its channel is missing)"
                .to_string(),
        ),
        (_, None) => {
            looked.push("the rustup folder (RUSTUP_HOME and HOME are not set)".to_string());
        }
    }
    Err(format!(
        "no cargo that honours the pinned toolchain was found, so shprd was not built; looked at: {}",
        looked.join("; ")
    ))
}

/// The last lines of a command's output, as one short reason.
fn tail(stderr: &[u8], stdout: &[u8]) -> String {
    let mut text = String::from_utf8_lossy(stderr).into_owned();
    if text.trim().is_empty() {
        text = String::from_utf8_lossy(stdout).into_owned();
    }
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let from = lines.len().saturating_sub(6);
    let joined = lines[from..].join(" / ");
    if joined.chars().count() > 500 {
        let cut: String = joined.chars().take(500).collect();
        format!("{cut}…")
    } else {
        joined
    }
}

fn alive(pid: u32) -> bool {
    Command::new("/bin/kill")
        .args(["-0", "--", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether `pid` still looks like a shprd service: a recorded pid can outlive
/// its process and be handed to another, and that one is not ours to stop.
fn looks_like_service(pid: u32) -> bool {
    Command::new("/bin/ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|output| {
            let line = String::from_utf8_lossy(&output.stdout);
            line.contains("shprd") && line.contains("serve")
        })
}

fn signal(name: &str, pid: u32) {
    let _ = Command::new("/bin/kill")
        .args([name, "--", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// `GET /api/health` on `port`, and the version it reports when it says ok.
fn health(port: u16) -> Option<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(3)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = agent
        .get(&format!("http://127.0.0.1:{port}/api/health"))
        .call()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let text = response.body_mut().read_to_string().ok()?;
    let body: serde_json::Value = serde_json::from_str(&text).ok()?;
    body.get("ok")
        .and_then(serde_json::Value::as_bool)
        .filter(|ok| *ok)?;
    body.get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// Percent-encodes `text` for a query value.
fn query_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `GET /api/health/repos` on `port`: the service folds every repository it
/// serves. `Ok` when none fails (or when the service has no such route, which
/// an old build is); the repositories that could not be folded otherwise.
///
/// `repo` is the repository being updated: the service folds it too, because a
/// service that has only just started has registered no repository yet, and
/// the check would otherwise fold nothing and pass any build.
fn repos_fold(port: u16, repo: &Path) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = agent
        .get(&format!(
            "http://127.0.0.1:{port}/api/health/repos?folder={}",
            query_escape(&repo.to_string_lossy())
        ))
        .call()
        .map_err(|err| format!("the repository check did not answer: {err}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "the repository check answered {}",
            response.status()
        ));
    }
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("the repository check was unreadable: {err}"))?;
    let body: serde_json::Value = serde_json::from_str(&text)
        .map_err(|err| format!("the repository check was unreadable: {err}"))?;
    if body.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
        return Ok(());
    }
    let failed: Vec<String> = body
        .get("failed")
        .and_then(serde_json::Value::as_array)
        .map(|list| {
            list.iter()
                .map(|item| {
                    format!(
                        "{}: {}",
                        item.get("id")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("?"),
                        item.get("error")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("cannot be folded")
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    Err(format!(
        "the new build cannot read a repository's log ({})",
        failed.join("; ")
    ))
}

impl Machine<'_> {
    /// Stops the recorded service; false when there was no record. Leaves the
    /// `restarting` mark up, which the health wait takes down.
    fn stop_service(&self) -> Result<bool, String> {
        let Some(record) = self.record() else {
            return Ok(false);
        };
        *self.old_id.borrow_mut() = Some(record.id.clone());
        // The window's footer starts a service that is not there: this file
        // tells it that this helper is replacing it, so the two never both start.
        let _ = fs::write(self.args.state_dir.join(RESTARTING), unix_now().to_string());
        if let Err(why) = self.stop_recorded(&record) {
            let _ = fs::remove_file(self.args.state_dir.join(RESTARTING));
            return Err(why);
        }
        Ok(true)
    }

    /// Starts `shprd serve` as the footer does: a kept herdr-core terminal named
    /// `shprd-service`, in the state directory, with this process's `PATH`. When
    /// `hc` cannot do it the service is started detached instead, so it comes up
    /// either way.
    fn start_service(&self) -> Result<(), String> {
        let hc = std::env::var("SHPRD_HC").unwrap_or_else(|_| "hc".to_string());
        let path = std::env::var("PATH").unwrap_or_default();
        self.start_service_with(&hc, &path)
    }

    fn start_service_with(&self, hc: &str, path: &str) -> Result<(), String> {
        // Both hc calls carry a deadline: a Herdr window that stopped answering
        // must not hold the helper (and the machine-wide update lock) for ever.
        // A timed-out `run` is an error, so the detached start below takes over.
        let _ = shprd_core::spawn::output_timeout(
            Command::new(hc).args(["kill", SERVICE_TERMINAL]),
            HC_TIMEOUT,
        );
        let mut run = Command::new(hc);
        run.args([
            "run",
            "--bg",
            "--keep",
            "--no-parent",
            "--name",
            SERVICE_TERMINAL,
        ])
        .arg("--cwd")
        .arg(&self.args.state_dir)
        .args(["--", "/usr/bin/env"])
        .arg(format!("PATH={path}"))
        .arg(&self.args.install_path)
        .arg("serve");
        let ran = shprd_core::spawn::output_timeout(&mut run, HC_TIMEOUT);
        match ran {
            Ok(output) if output.status.success() => Ok(()),
            other => {
                let why = match other {
                    Ok(output) => tail(&output.stderr, &output.stdout),
                    Err(err) => err.to_string(),
                };
                use std::os::unix::process::CommandExt;
                let log = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.work().join("service.log"))
                    .map_err(|err| format!("hc could not start it ({why}); no log: {err}"))?;
                let err_log = log.try_clone().map_err(|err| err.to_string())?;
                Command::new(&self.args.install_path)
                    .arg("serve")
                    .current_dir(&self.args.state_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::from(log))
                    .stderr(Stdio::from(err_log))
                    .process_group(0)
                    .spawn()
                    .map(|_| ())
                    .map_err(|err| format!("hc could not start it ({why}); {err}"))
            }
        }
    }

    /// Stops the service `record` names, by its recorded pid.
    fn stop_recorded(&self, record: &ServiceRecord) -> Result<(), String> {
        if !alive(record.pid) {
            return Ok(());
        }
        if !looks_like_service(record.pid) {
            return Err(format!(
                "pid {} no longer looks like shprd, so it was not stopped",
                record.pid
            ));
        }
        // Never signal a service in the middle of a pass: wait for the pass.
        let pass_deadline = Instant::now() + PASS_WAIT;
        while alive(record.pid)
            && pass_in_flight(&self.args.state_dir)
            && Instant::now() < pass_deadline
        {
            std::thread::sleep(Duration::from_millis(500));
        }
        signal("-TERM", record.pid);
        // A pass that began just before the signal still finishes on its own, so
        // the wait runs past `STOP_WAIT` while one is in flight, up to the bound.
        let started = Instant::now();
        while alive(record.pid) {
            let waited = started.elapsed();
            let over = waited >= STOP_WAIT && !pass_in_flight(&self.args.state_dir);
            if over || waited >= PASS_WAIT + STOP_WAIT {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if alive(record.pid) {
            // It was asked, politely, and did not go: the same pid is stopped.
            signal("-KILL", record.pid);
            std::thread::sleep(Duration::from_millis(300));
        }
        if alive(record.pid) {
            return Err(format!(
                "the running service (pid {}) did not stop",
                record.pid
            ));
        }
        Ok(())
    }

    /// Waits for a service other than the one that was asked to stop to answer.
    fn wait_for_new_service(&self) -> Result<String, String> {
        self.wait_for_new_service_checking(false)
    }

    /// As [`Self::wait_for_new_service`]; with `fold`, the service must also
    /// fold every repository it serves, or the wait fails.
    fn wait_for_new_service_checking(&self, fold: bool) -> Result<String, String> {
        let result = self.wait_inner(fold);
        let _ = fs::remove_file(self.args.state_dir.join(RESTARTING));
        result
    }

    fn wait_inner(&self, fold: bool) -> Result<String, String> {
        let old = self.old_id.borrow().clone();
        let deadline = Instant::now() + Duration::from_secs(self.args.health_timeout_secs);
        loop {
            if let Some(record) = self.record()
                && old.as_deref() != Some(record.id.as_str())
                && alive(record.pid)
                && let Some(version) = health(record.port)
            {
                if fold {
                    repos_fold(record.port, &self.args.repo)?;
                }
                return Ok(version);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "no healthy service answered within {} seconds",
                    self.args.health_timeout_secs
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

impl Steps for Machine<'_> {
    fn head(&self) -> Result<String, String> {
        let git = self.repo_git();
        let base = self.args.base.as_str();
        if !self.args.local {
            // The forge merged it on the remote: look at the remote's branch.
            let _ = git.run(&["fetch", "--quiet", "origin", base]);
            if let Ok(sha) = git.rev_parse(&format!("refs/remotes/origin/{base}")) {
                return Ok(sha);
            }
        }
        git.rev_parse(&format!("refs/heads/{base}"))
            .map_err(|err| format!("cannot read {base}: {err}"))
    }

    fn baseline(&self, head: &str) -> Option<String> {
        let modified = fs::metadata(&self.args.install_path)
            .ok()?
            .modified()
            .ok()?;
        let secs = modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        let found = self
            .repo_git()
            .run(&["rev-list", "-1", &format!("--before={secs}"), head])
            .ok()?;
        let found = found.trim();
        (!found.is_empty()).then(|| found.to_string())
    }

    fn changed(&self, from: &str, to: &str) -> Result<Vec<String>, String> {
        shprd_git::changed::changed_paths(&self.args.repo, from, to).map_err(|err| err.to_string())
    }

    fn build(&self, head: &str) -> Result<PathBuf, String> {
        let command = self.build_command()?;
        self.clear_worktree();
        fs::create_dir_all(self.work()).map_err(|err| err.to_string())?;
        let wt = self.worktree();
        self.repo_git()
            .run(&["worktree", "add", "--detach", &wt.to_string_lossy(), head])
            .map_err(|err| format!("could not check out {head}: {err}"))?;
        let Some((program, rest)) = command.split_first() else {
            return Err(String::from("no build command"));
        };
        let result = run_build(program, rest, &wt, &self.target(), BUILD_TIMEOUT);
        self.clear_worktree();
        let output = result?;
        if !output.status.success() {
            return Err(tail(&output.stderr, &output.stdout));
        }
        let built = self.target().join("release").join("shprd");
        if built.is_file() {
            Ok(built)
        } else {
            Err(format!("the build left no binary at {}", built.display()))
        }
    }

    fn swap(&self, built: &Path) -> Result<(), String> {
        let live = &self.args.install_path;
        let fresh = self.sibling(".new");
        let prev = self.sibling(".prev");
        fs::copy(built, &fresh).map_err(|err| format!("{}: {err}", fresh.display()))?;
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&fresh, fs::Permissions::from_mode(0o755))
                .map_err(|err| format!("{}: {err}", fresh.display()))?;
        }
        if live.exists() {
            // A hard link, not a rename: the live path never has a moment with no
            // binary behind it (a worker running `shprd agent ...` in that gap
            // would get "command not found").
            let _ = fs::remove_file(&prev);
            fs::hard_link(live, &prev).map_err(|err| format!("{}: {err}", prev.display()))?;
        }
        // One rename over the live path replaces it atomically.
        if let Err(err) = fs::rename(&fresh, live) {
            return Err(format!("{}: {err}", live.display()));
        }
        Ok(())
    }

    fn install_desktop(&self) -> Result<(), String> {
        let mut command = Command::new(&self.args.install_path);
        command.arg("--home").arg(&self.args.home_dir).args([
            "install",
            "herdr-desktop",
            "--allow-agent",
        ]);
        if let Some(app_home) = &self.args.app_home {
            command.arg("--app-home").arg(app_home);
        }
        // The new binary installs the desktop it carries, not a tree an
        // environment variable names.
        let output = command
            .env_remove("SHPRD_HOST_DIR")
            .stdin(Stdio::null())
            .output()
            .map_err(|err| format!("{}: {err}", self.args.install_path.display()))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "the desktop install failed: {}",
                tail(&output.stderr, &output.stdout)
            ))
        }
    }

    fn say(&self, line: &str) {
        println!("{line}");
        if self.args.no_news {
            return;
        }
        let ctx = Ctx::new(self.args.repo.clone(), Actor::Engine, true, true)
            .with_home(Some(self.args.home_dir.clone()));
        let Ok(state) = ctx.state() else {
            return;
        };
        let (_, host) = crate::host::select();
        let news = crate::cmd::live_news::LiveNews::new(
            host,
            &self.args.home_dir,
            &self.args.repo,
            crate::cmd::tick::agent_roots(&self.args.home_dir),
        );
        use shprd_server::Coordinator;
        if let Some(pane) = news.pane(&state)
            && let Err(why) = news.tell(&pane, line)
        {
            eprintln!("the coordinator was not told: {why}");
        }
    }

    fn escalate(&self, body: &str, default_action: &str) {
        let ctx = Ctx::new(self.args.repo.clone(), Actor::Engine, true, true)
            .with_home(Some(self.args.home_dir.clone()));
        let kind = EventKind::Escalated {
            task: None,
            body: shprd_core::gate::tag_update_repo(body, &self.args.repo.to_string_lossy()),
            default_action: default_action.to_string(),
        };
        if let Err(why) = ctx.commit(kind) {
            eprintln!("the person was not told: {why}");
        }
    }

    fn restart(&self) -> Result<(), String> {
        if !self.stop_service()? {
            // No service is running, so nothing stops; whatever starts one gets
            // the new binary.
            return Ok(());
        }
        // The helper starts the new service itself, the way the footer does, so
        // the service is back whether or not the Herdr window is in front.
        self.start_service()
    }

    fn healthy(&self) -> Result<String, String> {
        self.wait_for_new_service_checking(true)
    }

    fn rollback(&self) -> Result<(), String> {
        let live = &self.args.install_path;
        let prev = self.sibling(".prev");
        if !prev.exists() {
            return Err(format!("there is no {} to go back to", prev.display()));
        }
        // Whatever service is up now runs the bad binary: it is stopped by its
        // recorded pid first, then the old file goes back.
        self.stop_service()?;
        put_previous_back(live, &prev)?;
        let installed = self.install_desktop();
        let started = self.start_service();
        let up = match started {
            Ok(()) => self.wait_for_new_service(),
            Err(why) => {
                let _ = fs::remove_file(self.args.state_dir.join(RESTARTING));
                Err(why)
            }
        };
        installed?;
        up.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::os::unix::fs::symlink;

    fn args_in(root: &Path, install: &Path) -> SelfUpdateArgs {
        fs::create_dir_all(root.join("state")).unwrap();
        SelfUpdateArgs {
            work_dir: root.join("work"),
            state_dir: root.join("state"),
            repo: root.join("repo"),
            base: "main".into(),
            local: true,
            install_path: install.to_path_buf(),
            home_dir: root.join("home"),
            app_home: None,
            health_timeout_secs: 1,
            no_news: true,
            build: Vec::new(),
        }
    }

    fn script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn the_update_starts_the_service_itself_in_the_footers_kept_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let log = root.join("hc.log");
        let hc = root.join("hc");
        script(&hc, &format!("echo \"$@\" >> {}", log.display()));
        let install = root.join("shprd");
        script(&install, "exit 0");
        let args = args_in(&root, &install);
        let machine = Machine::new(&args);
        machine
            .start_service_with(hc.to_str().unwrap(), "/usr/bin:/bin")
            .unwrap();
        let said = fs::read_to_string(&log).unwrap();
        assert!(said.contains("kill shprd-service"), "{said}");
        assert!(
            said.contains(&format!(
                "run --bg --keep --no-parent --name shprd-service --cwd {} -- /usr/bin/env PATH=/usr/bin:/bin {} serve",
                root.join("state").display(),
                install.display()
            )),
            "{said}"
        );
    }

    #[test]
    fn when_hc_cannot_start_it_the_service_is_started_detached() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let hc = root.join("hc");
        script(&hc, "echo no core >&2; exit 1");
        let install = root.join("shprd");
        let started = root.join("started");
        script(&install, &format!("echo up > {}", started.display()));
        let args = args_in(&root, &install);
        fs::create_dir_all(&args.work_dir).unwrap();
        let machine = Machine::new(&args);
        machine
            .start_service_with(hc.to_str().unwrap(), "/usr/bin:/bin")
            .unwrap();
        for _ in 0..50 {
            if started.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(started.exists(), "the fallback never ran serve");
    }

    #[test]
    fn a_hung_build_is_stopped_at_its_deadline() {
        let dir = tempfile::TempDir::new().unwrap();
        let started = Instant::now();
        let err = run_build(
            "sleep",
            &["30".to_string()],
            dir.path(),
            dir.path(),
            Duration::from_millis(300),
        )
        .unwrap_err();
        assert!(err.contains("stopped"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn the_rollback_replaces_the_live_binary_in_one_rename() {
        let dir = tempfile::TempDir::new().unwrap();
        let live = dir.path().join("shprd");
        let prev = dir.path().join("shprd.prev");
        fs::write(&live, "new").unwrap();
        fs::write(&prev, "old").unwrap();
        put_previous_back(&live, &prev).unwrap();
        assert_eq!(fs::read_to_string(&live).unwrap(), "old");
        assert!(!prev.exists());
        assert!(!dir.path().join("shprd.bad").exists(), "no moved-away copy");
    }

    #[test]
    fn a_wait_takes_the_restarting_mark_down() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let install = root.join("shprd");
        script(&install, "exit 0");
        let args = args_in(&root, &install);
        fs::write(root.join("state").join(RESTARTING), "1").unwrap();
        let machine = Machine::new(&args);
        assert!(machine.wait_for_new_service().is_err());
        assert!(!root.join("state").join(RESTARTING).exists());
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "#!/bin/sh\n").unwrap();
    }

    /// A repo pinned to 1.99.1, a cargo home and a rustup home in `root`.
    fn places(root: &Path) -> CargoPlaces {
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        fs::write(
            repo.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.99.1\"\n",
        )
        .unwrap();
        CargoPlaces {
            cargo_home: Some(root.join("cargo")),
            rustup_home: Some(root.join("rustup")),
            repo,
        }
    }

    fn no_rustup(_: &Path) -> Option<PathBuf> {
        None
    }

    #[test]
    fn a_working_cargo_home_cargo_is_used_first() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        let cargo = dir.path().join("cargo/bin/cargo");
        touch(&cargo);
        touch(&dir.path().join("rustup/toolchains/1.99.1-x/bin/cargo"));
        assert_eq!(find_cargo(&places, &no_rustup), Ok(cargo));
    }

    #[test]
    fn a_dangling_cargo_home_link_falls_through_to_the_toolchain_folder() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        fs::create_dir_all(dir.path().join("cargo/bin")).unwrap();
        symlink("rustup", dir.path().join("cargo/bin/cargo")).unwrap();
        symlink(
            "/nonexistent/rustup-init",
            dir.path().join("cargo/bin/rustup"),
        )
        .unwrap();
        let tool = dir
            .path()
            .join("rustup/toolchains/1.99.1-aarch64-apple-darwin/bin/cargo");
        touch(&tool);
        touch(
            &dir.path()
                .join("rustup/toolchains/1.50.0-aarch64-apple-darwin/bin/cargo"),
        );
        assert_eq!(find_cargo(&places, &no_rustup), Ok(tool));
    }

    #[test]
    fn rustup_which_comes_before_the_toolchain_folder() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        touch(&dir.path().join("rustup/toolchains/1.99.1-x/bin/cargo"));
        let which = dir.path().join("brew/cargo");
        touch(&which);
        let answer = which.clone();
        assert_eq!(
            find_cargo(&places, &move |_| Some(answer.clone())),
            Ok(which)
        );
    }

    #[test]
    fn nothing_found_names_every_place_in_plain_words() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        let err = find_cargo(&places, &no_rustup).unwrap_err();
        assert!(err.contains("cargo/bin/cargo"), "{err}");
        assert!(err.contains("rustup which cargo"), "{err}");
        assert!(err.contains("1.99.1 toolchain folder"), "{err}");
    }
}

#[cfg(test)]
mod pass_marker_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn a_marker_file_means_a_pass_is_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!pass_in_flight(dir.path()));
        fs::write(dir.path().join("something-else"), "1").unwrap();
        assert!(!pass_in_flight(dir.path()));
        let marker = dir
            .path()
            .join(format!("{}abc", shprd_server::tick::PASS_MARKER_PREFIX));
        // A marker names a live pid (this test's own): in flight, however old.
        fs::write(&marker, std::process::id().to_string()).unwrap();
        assert!(pass_in_flight(dir.path()));
        // A marker whose service is gone says nothing.
        fs::write(&marker, "0").unwrap();
        assert!(!pass_in_flight(dir.path()));
        fs::write(&marker, "not a pid").unwrap();
        assert!(!pass_in_flight(dir.path()));
        fs::write(&marker, std::process::id().to_string()).unwrap();
        fs::remove_file(&marker).unwrap();
        assert!(!pass_in_flight(dir.path()));
    }

    #[test]
    fn a_marker_in_a_repositorys_folder_is_a_pass_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = shprd_server::repo_dir_in(dir.path(), Path::new("/some/repo"));
        fs::create_dir_all(&repo_dir).unwrap();
        assert!(!pass_in_flight(dir.path()));
        let marker = repo_dir.join(format!("{}api-1-0", shprd_server::tick::PASS_MARKER_PREFIX));
        fs::write(&marker, std::process::id().to_string()).unwrap();
        assert!(pass_in_flight(dir.path()));
        fs::write(&marker, "0").unwrap();
        assert!(!pass_in_flight(dir.path()));
    }
}
