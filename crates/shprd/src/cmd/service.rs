//! `shprd service restart`: restart the running service on the binary at its path.
//!
//! The service never swaps its own binary or judges whether the new one came up,
//! so this verb does, from outside: it waits until no pass is mid-write (the
//! service keeps a marker file in its state directory while a pass runs), stops
//! the recorded service by its pid, starts one on the binary, waits for
//! `/api/health` to answer from a service other than the old one, and says which
//! version it was and which it is. It is useful after any upgrade, a Homebrew one
//! included, and it is what a repository's `after_land` hook calls to run a
//! freshly built binary.
//!
//! While it works it leaves a `restarting` file in the state directory, which the
//! service reads to bring a tunnel back (see `shprd_server::tunnels`) and the
//! desktop's footer reads to hold back its own start of a service.
//!
//! No path is built in: the state directory comes from the same home the service
//! uses, and the binary is this process's own file unless `--binary` names one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use serde_json::json;
use shprd_server::ServiceRecord;

use crate::cli::{ServiceCommand, ServiceRestartArgs};
use crate::ctx::{CliError, resolve_home, resolve_state_home};

/// The kept herdr-core terminal the service runs in; the window's footer uses
/// the same name (`SERVICE_TERMINAL` in `host/herdr-desktop/mods/lib/client.js`).
const SERVICE_TERMINAL: &str = "shprd-service";

/// The file in the state directory that says a restart is replacing the service;
/// the footer does not start one while it is fresh.
const RESTARTING: &str = "restarting";

/// How long one `hc` call of the restart may run before it is killed.
const HC_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the old service has to exit after it is asked to, once no pass is
/// in flight. A shutdown ends long polls at once, so what is left is closing
/// sockets and the tunnel.
const STOP_WAIT: Duration = Duration::from_secs(60);

/// The longest the restart waits for a pass in flight, before the signal and
/// after it. A pass may be in a landing that waits on a push or on `gh`, and
/// killing it there leaves a merge unrecorded, so a pass is never judged by its
/// age: it counts while the service that wrote the marker is alive. This bound
/// is only a last guard against a pass that hangs for ever.
const PASS_WAIT: Duration = Duration::from_secs(2 * 60 * 60);

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Runs one `shprd service` verb.
pub fn run(cmd: &ServiceCommand, home: Option<&Path>, json: bool) -> Result<(), CliError> {
    match cmd {
        ServiceCommand::Restart(args) => restart(args, home, json),
    }
}

fn restart(args: &ServiceRestartArgs, home: Option<&Path>, json: bool) -> Result<(), CliError> {
    let home = resolve_home(home)?;
    let state_dir = shprd_server::state_dir(&resolve_state_home(&home));
    let binary = match &args.binary {
        Some(path) => path.clone(),
        None => std::env::current_exe()
            .map_err(|err| CliError::other(anyhow!("the running binary's file: {err}")))?,
    };
    let restart = Restart {
        state_dir,
        binary,
        hc: std::env::var("SHPRD_HC").unwrap_or_else(|_| "hc".to_string()),
        health_timeout: Duration::from_secs(args.health_timeout_secs),
    };
    match restart.run().map_err(|why| CliError::other(anyhow!(why)))? {
        Restarted::NotRunning => {
            if json {
                println!("{}", json!({"restarted": false, "running": false}));
            } else {
                println!("no shprd service is running, so there is nothing to restart");
            }
        }
        Restarted::Done { old, new } => {
            if json {
                println!(
                    "{}",
                    json!({"restarted": true, "old_version": old, "new_version": new})
                );
            } else {
                println!("restarted shprd: {old} -> {new}");
            }
        }
    }
    Ok(())
}

/// What a restart did.
#[derive(Debug, PartialEq, Eq)]
pub enum Restarted {
    /// No service was recorded as running.
    NotRunning,
    /// The old service stopped and a new one answered its health check.
    Done {
        /// The version that was running.
        old: String,
        /// The version that answered afterwards.
        new: String,
    },
}

/// One restart: where the service keeps its record, and the binary to start.
struct Restart {
    /// The service's state directory, where `service.json` names the pid.
    state_dir: PathBuf,
    /// The binary the new service runs.
    binary: PathBuf,
    /// The herdr-core client that starts it in the kept terminal.
    hc: String,
    /// How long the new service has to answer its health check.
    health_timeout: Duration,
}

impl Restart {
    fn run(&self) -> Result<Restarted, String> {
        let Some(record) = self.record() else {
            return Ok(Restarted::NotRunning);
        };
        if !alive(record.pid) {
            return Ok(Restarted::NotRunning);
        }
        // The window's footer starts a service that is not there: this file tells
        // it that a restart is replacing it, so the two never both start.
        let _ = fs::write(self.state_dir.join(RESTARTING), unix_now().to_string());
        let result = self.replace(&record);
        let _ = fs::remove_file(self.state_dir.join(RESTARTING));
        result.map(|new| Restarted::Done {
            old: record.version,
            new,
        })
    }

    fn replace(&self, record: &ServiceRecord) -> Result<String, String> {
        self.stop_recorded(record)?;
        self.start_service()?;
        self.wait_for_new_service(&record.id)
    }

    fn record(&self) -> Option<ServiceRecord> {
        let text = fs::read_to_string(self.state_dir.join("service.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Starts `shprd serve` as the footer does: a kept herdr-core terminal named
    /// `shprd-service`, in the state directory, with this process's `PATH`. When
    /// `hc` cannot do it the service is started detached instead, so it comes up
    /// either way.
    fn start_service(&self) -> Result<(), String> {
        let path = std::env::var("PATH").unwrap_or_default();
        self.start_service_with(&self.hc, &path)
    }

    fn start_service_with(&self, hc: &str, path: &str) -> Result<(), String> {
        // Both hc calls carry a deadline: a Herdr window that stopped answering
        // must not hold the restart for ever. A timed-out `run` is an error, so
        // the detached start below takes over.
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
        .arg(&self.state_dir)
        .args(["--", "/usr/bin/env"])
        .arg(format!("PATH={path}"))
        .arg(&self.binary)
        .arg("serve");
        match shprd_core::spawn::output_timeout(&mut run, HC_TIMEOUT) {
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
                    .open(self.state_dir.join("service.log"))
                    .map_err(|err| format!("hc could not start it ({why}); no log: {err}"))?;
                let err_log = log.try_clone().map_err(|err| err.to_string())?;
                Command::new(&self.binary)
                    .arg("serve")
                    .current_dir(&self.state_dir)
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

    /// Stops the service `record` names, by its recorded pid, once no pass is
    /// mid-write.
    fn stop_recorded(&self, record: &ServiceRecord) -> Result<(), String> {
        if !looks_like_service(record.pid) {
            return Err(format!(
                "pid {} no longer looks like shprd, so it was not stopped",
                record.pid
            ));
        }
        // Never signal a service in the middle of a pass: wait for the pass.
        let pass_deadline = Instant::now() + PASS_WAIT;
        while alive(record.pid) && pass_in_flight(&self.state_dir) && Instant::now() < pass_deadline
        {
            std::thread::sleep(Duration::from_millis(500));
        }
        signal("-TERM", record.pid);
        // A pass that began just before the signal still finishes on its own, so
        // the wait runs past `STOP_WAIT` while one is in flight, up to the bound.
        let started = Instant::now();
        while alive(record.pid) {
            let waited = started.elapsed();
            let over = waited >= STOP_WAIT && !pass_in_flight(&self.state_dir);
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

    /// Waits for a service other than `old_id` to answer its health check, and
    /// returns the version it reports.
    fn wait_for_new_service(&self, old_id: &str) -> Result<String, String> {
        let deadline = Instant::now() + self.health_timeout;
        loop {
            if let Some(record) = self.record()
                && record.id != old_id
                && alive(record.pid)
                && let Some(version) = health(record.port)
            {
                return Ok(version);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "no healthy service answered within {} seconds",
                    self.health_timeout.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// Whether a service pass is running, by the marker files it keeps in the state
/// directory. A marker holds its service's pid, and counts while that process is
/// alive; one left by a service that died says nothing.
fn pass_in_flight(state_dir: &Path) -> bool {
    // A registered repository's service keeps its markers in its own folder
    // under `repos/` (the pass marker and the API work marker both), so those
    // folders are read as well as the shared one.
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A fake health endpoint answering `{"ok":true,"version":<version>}`.
    fn fake_health(version: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = format!("{{\"ok\":true,\"version\":\"{version}\"}}");
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        port
    }

    fn write_record(state: &Path, id: &str, pid: u32, port: u16, version: &str) {
        let record = ServiceRecord {
            port,
            id: id.into(),
            pid,
            version: version.into(),
            root: String::new(),
            user_key: String::new(),
        };
        fs::write(
            state.join("service.json"),
            serde_json::to_string(&record).unwrap(),
        )
        .unwrap();
    }

    /// Starts a stand-in service: a script run as `<dir>/shprd serve`, which
    /// `ps` shows as a shprd serve.
    fn old_service(root: &Path) -> u32 {
        let fake = root.join("old").join("shprd");
        fs::create_dir_all(fake.parent().unwrap()).unwrap();
        // Not `exec`: the shell stays the process, so `ps` shows `shprd serve`.
        script(&fake, "sleep 20");
        let mut child = Command::new(&fake).arg("serve").spawn().unwrap();
        let pid = child.id();
        // Reaped when it exits, so a stopped service is not a zombie `kill -0` sees.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        pid
    }

    #[test]
    fn a_restart_waits_for_a_pass_stops_the_old_service_and_reports_both_versions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();
        let old = old_service(&root);
        let port = fake_health("2.0.0");
        write_record(&state, "old", old, port, "1.0.0");
        // The new binary writes the record a new service would, then stays up.
        let new_bin = root.join("shprd");
        let record = serde_json::to_string(&ServiceRecord {
            port,
            id: "new".into(),
            pid: std::process::id(),
            version: "2.0.0".into(),
            root: String::new(),
            user_key: String::new(),
        })
        .unwrap();
        script(
            &new_bin,
            &format!("echo '{record}' > {}/service.json", state.display()),
        );
        let hc = root.join("hc");
        script(&hc, "exit 1");
        // A pass is mid-write: the stop waits for it to end.
        let marker = state.join(format!("{}x", shprd_server::tick::PASS_MARKER_PREFIX));
        fs::write(&marker, std::process::id().to_string()).unwrap();
        let clear = marker.clone();
        let cleared_at = std::sync::Arc::new(std::sync::Mutex::new(None));
        let seen = std::sync::Arc::clone(&cleared_at);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            fs::remove_file(&clear).unwrap();
            *seen.lock().unwrap() = Some(Instant::now());
        });
        let restart = Restart {
            state_dir: state.clone(),
            binary: new_bin,
            hc: hc.to_str().unwrap().to_string(),
            health_timeout: Duration::from_secs(10),
        };
        let started = Instant::now();
        let result = restart.run().unwrap();
        assert_eq!(
            result,
            Restarted::Done {
                old: "1.0.0".into(),
                new: "2.0.0".into()
            }
        );
        assert!(
            started.elapsed() >= Duration::from_millis(1100),
            "the restart did not wait for the pass"
        );
        assert!(
            !state.join(RESTARTING).exists(),
            "the restarting mark is taken down"
        );
    }

    #[test]
    fn a_service_that_never_answers_is_a_failed_restart() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();
        let restart = Restart {
            state_dir: state.clone(),
            binary: root.join("shprd"),
            hc: "hc".into(),
            health_timeout: Duration::from_millis(500),
        };
        write_record(&state, "old", 0, 1, "1.0.0");
        assert!(restart.wait_for_new_service("old").is_err());
        // Even a record with a different id is not healthy if nothing answers.
        write_record(&state, "new", std::process::id(), 1, "2.0.0");
        let err = restart.wait_for_new_service("old").unwrap_err();
        assert!(err.contains("no healthy service"), "{err}");
    }

    #[test]
    fn no_recorded_service_is_nothing_to_restart() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let restart = Restart {
            state_dir: root.clone(),
            binary: root.join("shprd"),
            hc: "hc".into(),
            health_timeout: Duration::from_millis(100),
        };
        assert_eq!(restart.run().unwrap(), Restarted::NotRunning);
    }

    #[test]
    fn the_service_is_started_in_the_footers_kept_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let log = root.join("hc.log");
        let hc = root.join("hc");
        script(&hc, &format!("echo \"$@\" >> {}", log.display()));
        let install = root.join("shprd");
        script(&install, "exit 0");
        fs::create_dir_all(root.join("state")).unwrap();
        let restart = Restart {
            state_dir: root.join("state"),
            binary: install.clone(),
            hc: "hc".into(),
            health_timeout: Duration::from_secs(1),
        };
        restart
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
        fs::create_dir_all(root.join("state")).unwrap();
        let restart = Restart {
            state_dir: root.join("state"),
            binary: install,
            hc: "hc".into(),
            health_timeout: Duration::from_secs(1),
        };
        restart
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
    fn a_marker_file_means_a_pass_is_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!pass_in_flight(dir.path()));
        fs::write(dir.path().join("something-else"), "1").unwrap();
        assert!(!pass_in_flight(dir.path()));
        let marker = dir
            .path()
            .join(format!("{}abc", shprd_server::tick::PASS_MARKER_PREFIX));
        fs::write(&marker, std::process::id().to_string()).unwrap();
        assert!(pass_in_flight(dir.path()));
        fs::write(&marker, "0").unwrap();
        assert!(!pass_in_flight(dir.path()));
        fs::write(&marker, "not a pid").unwrap();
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
