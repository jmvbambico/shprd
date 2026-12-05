//! The service's own files, its listener and its lifecycle.
//!
//! A client finds the service the way Shepherdr's window does: the state
//! directory holds `<state>/shprd/service.json` (`{port, id, pid, version}`) and
//! a token file only the owner can read. The client reads the port, confirms the
//! `id` at `GET /api/health`, and only then sends the token.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shprd_agents::data::DataDir;
use tokio::net::TcpListener;

use crate::api::Paths;
use crate::error::ServerError;

/// The version every answer reports.
pub const VERSION: &str = shprd_api::VERSION;

/// Where this service keeps its discovery files: `<state_home>/shprd`.
///
/// The state home itself comes from [`state_home`], resolved once by the binary,
/// so the service never reads `$XDG_STATE_HOME` or `$HOME` for itself.
pub fn state_dir(state_home: &Path) -> PathBuf {
    state_home.join("shprd")
}

/// Where one repository's own files live under the service: `<state_home>/shprd/repos/<name>-<hash>`.
///
/// One service serves every repository (SHPR-77), so this directory holds only
/// what belongs to one repository: its change file and its last pass. The
/// discovery record, the token, the web password, the sessions and the tunnel's
/// record are the service's own and live in [`state_dir`]. The name is the
/// folder's name, for a person looking at the disk; the hash (FNV-1a over the
/// whole path) keeps two folders of the same name apart.
pub fn repo_state_dir(state_home: &Path, root: &Path) -> PathBuf {
    repo_dir_in(&state_dir(state_home), root)
}

/// The data directory of the repository at `root` inside the service's state
/// directory `state_dir`: `<state_dir>/repos/<name>-<hash>`. Its name is also the
/// repository's stable id in the API.
pub fn repo_dir_in(state_dir: &Path, root: &Path) -> PathBuf {
    // The same folder reached through a symlink (macOS's `/var` and `/private/var`)
    // is one repository, so it is one directory.
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in root.display().to_string().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let name: String = root
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("repo")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    state_dir.join("repos").join(format!("{name}-{hash:016x}"))
}

/// The state home for `home`: `xdg_state_home` (the `$XDG_STATE_HOME` the caller
/// read) when it names a directory, else `<home>/.local/state`.
///
/// The value is an argument rather than an environment lookup so the one place
/// that reads `$XDG_STATE_HOME` is the binary's wiring, and a test that names its
/// own home can never write into the developer's state directory. An empty value
/// is unset, which is what the XDG specification says.
pub fn state_home(home: &Path, xdg_state_home: Option<&OsStr>) -> PathBuf {
    match xdg_state_home.filter(|value| !value.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => home.join(".local").join("state"),
    }
}

/// What `service.json` holds.
///
/// It is written on every start, so a client that found a stale file at least
/// sees a token check fail (`GET /api/health`'s `id`) instead of sending the
/// token to whatever now holds the port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceRecord {
    /// The port the service is listening on.
    pub port: u16,
    /// The service's identity for this process's lifetime.
    pub id: String,
    /// The process that wrote it.
    pub pid: u32,
    /// The service's version.
    pub version: String,
    /// The repository this service serves (an absolute path), so a client with
    /// several services running picks the one for the space it shows. Empty in a
    /// record an older service wrote.
    #[serde(default)]
    pub root: String,
    /// Where the person's user key file is (`<home>/.config/shprd/user.key`), so the
    /// desktop reads the very file this service writes and checks, whatever home it
    /// runs with. Only the path: the key itself is never in the record. Empty when the
    /// service has no home, and in a record an older service wrote.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_key: String,
}

/// A step the binary runs after an action appended an event.
///
/// The CLI's write path projects `<root>/.dagr/run.json` after every write. The
/// projection is the binary's, not the service's, so `shprd serve` passes that
/// same step in here rather than the server crate growing a second copy of it.
/// A failure is the step's own business: it must not turn a recorded write into
/// an error the client sees.
#[derive(Clone)]
pub struct AfterWrite {
    step: std::sync::Arc<dyn Fn(&Path) + Send + Sync>,
    /// Per repository: is a step running, and did another write arrive meanwhile.
    busy: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<PathBuf, bool>>>,
}

impl AfterWrite {
    /// Wraps `step`, which receives the repository the action wrote to.
    pub fn new(step: impl Fn(&Path) + Send + Sync + 'static) -> Self {
        Self {
            step: std::sync::Arc::new(step),
            busy: Default::default(),
        }
    }

    /// Runs the step for `repo`, once for every burst of writes.
    ///
    /// The step is a full projection of the log (NS30). A write that arrives
    /// while one is running does not start another full load: it marks the
    /// repository dirty and returns, and the running step goes round once more,
    /// so a burst of N writes costs at most two projections and the document
    /// still ends at the newest write. No lock is held while the step runs.
    pub fn call(&self, repo: &Path) {
        {
            let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
            match busy.get_mut(repo) {
                Some(dirty) => {
                    *dirty = true;
                    return;
                }
                None => {
                    busy.insert(repo.to_path_buf(), false);
                }
            }
        }
        // A step that panics must not leave the repository marked busy. A
        // panic propagates to this caller only; a write that set `dirty` while
        // it ran is not lost to the board for long, because the next write to
        // the repository starts a fresh pass over the whole log.
        // The normal exit removes the entry in the same lock hold that saw
        // `dirty == false`, so no write can slip in between the check and the
        // removal; the guard only covers a panic.
        struct Release<'a>(&'a AfterWrite, &'a Path, bool);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                if self.2 {
                    return;
                }
                let mut busy = self.0.busy.lock().unwrap_or_else(|e| e.into_inner());
                busy.remove(self.1);
            }
        }
        let mut release = Release(self, repo, false);
        loop {
            (self.step)(repo);
            let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
            match busy.get_mut(repo) {
                Some(dirty) if *dirty => *dirty = false,
                _ => {
                    busy.remove(repo);
                    release.2 = true;
                    return;
                }
            }
        }
    }
}

impl std::fmt::Debug for AfterWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AfterWrite")
    }
}

/// The discovery files in one state directory.
#[derive(Debug)]
pub struct ServiceFiles {
    dir: PathBuf,
    token: String,
    id: String,
    /// The repository this service serves, written into the record.
    root: String,
    /// The user key file's path, written into the record (never the key).
    user_key: String,
    /// The lock this service holds for its state directory, for its whole life.
    ///
    /// Only one service can be found through one `service.json`, so only one is
    /// allowed to serve one state directory at a time. The lock is what makes
    /// that true rather than hoped for: without it a second start would take the
    /// record over, and stopping either one would leave the other running and
    /// undiscoverable.
    _lock: fs::File,
}

impl ServiceFiles {
    /// Opens (or creates) the discovery files in `dir`, taking its lock.
    ///
    /// The directory is made private (`0700`), the token is reused when a
    /// previous start made one, and a new token is written `0600`. The identity
    /// is new on every start, because it is what a client uses to tell this
    /// process from whatever held the port before it.
    ///
    /// # Errors
    ///
    /// [`ServerError::AlreadyRunning`] when a service already holds this state
    /// directory: a second one could only fight over its `service.json`.
    pub fn prepare(dir: &Path) -> Result<Self, ServerError> {
        create_private_dir(dir)?;
        let lock = take_lock(dir)?;
        let token_path = dir.join("token");
        let token = match read_token(&token_path)? {
            Some(token) => token,
            None => {
                let token = random_hex(32)?;
                write_private(&token_path, token.as_bytes())?;
                token
            }
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            token,
            id: random_hex(16)?,
            root: String::new(),
            user_key: String::new(),
            _lock: lock,
        })
    }

    /// Names the repository this service serves, so `service.json` carries it.
    #[must_use]
    pub fn with_root(mut self, root: &Path) -> Self {
        let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        self.root = root.display().to_string();
        self
    }

    /// Names the user key file, so `service.json` carries its path (never the key).
    #[must_use]
    pub fn with_user_key(mut self, path: &Path) -> Self {
        self.user_key = path.display().to_string();
        self
    }

    /// The directory the files live in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the bearer token is kept.
    pub fn token_path(&self) -> PathBuf {
        self.dir.join("token")
    }

    /// Where the discovery record is kept.
    pub fn service_json_path(&self) -> PathBuf {
        self.dir.join("service.json")
    }

    /// The bearer token this service accepts.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// This start's identity.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Writes `service.json` for `port`, replacing any earlier one.
    pub fn write_record(&self, port: u16) -> Result<ServiceRecord, ServerError> {
        let record = ServiceRecord {
            port,
            id: self.id.clone(),
            pid: std::process::id(),
            version: VERSION.to_string(),
            root: self.root.clone(),
            user_key: self.user_key.clone(),
        };
        let text = serde_json::to_string(&record).map_err(|source| ServerError::Json {
            what: "service.json",
            source,
        })?;
        let path = self.service_json_path();
        let temporary = self.dir.join("service.json.tmp");
        write_private(&temporary, text.as_bytes())?;
        fs::rename(&temporary, &path).map_err(|source| ServerError::io(path, source))?;
        Ok(record)
    }

    /// Removes `service.json`, if this process is still the one it names.
    ///
    /// A second service started against the same state directory overwrites the
    /// record with its own; when the first one then stops, removing the file
    /// blindly would make the service that is still running undiscoverable, so
    /// the file is read first and only removed when its `id` is this start's.
    /// A missing or unreadable file is not a failure: it is the state a
    /// shutdown in the middle of another one leaves behind.
    pub fn remove_record(&self) -> Result<(), ServerError> {
        let path = self.service_json_path();
        let ours = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<ServiceRecord>(&text)
                .map(|record| record.id == self.id)
                // A record that will not parse is not proof of ownership, but
                // nothing else can find a service through it either: leave it
                // for the next start to overwrite.
                .unwrap_or(false),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(ServerError::io(path, err)),
        };
        if !ours {
            return Ok(());
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(ServerError::io(path, err)),
        }
    }

    /// Whether `service.json` currently names this process.
    pub fn owns_record(&self) -> bool {
        match fs::read_to_string(self.service_json_path()) {
            Ok(text) => serde_json::from_str::<ServiceRecord>(&text)
                .map(|record| record.id == self.id)
                .unwrap_or(false),
            Err(_) => false,
        }
    }
}

/// How long a start waits for a dying service to drop its lock, before it
/// decides the lock is not going anywhere.
///
/// It has to be long enough for the kernel to reap a killed process and release
/// its flock, which is usually milliseconds and, on a busy machine, can be a
/// second or two. The wait only ever costs a start that finds a lock nobody can
/// explain; a live service's record names a live pid, so that refusal is
/// immediate.
const SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// How often that wait looks at the lock again.
const SHUTDOWN_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// Takes this state directory's exclusive lock, or says who holds it.
///
/// The lock lives as long as the [`File`] does — for the service's whole
/// lifetime — and the kernel drops it when the process ends, however it ends,
/// so a crashed service never leaves the directory locked against its successor.
///
/// A kill is not instant: the kernel drops the lock when the process is reaped,
/// which can be a few hundred milliseconds after `SIGTERM`/`SIGKILL`, and a
/// `service.json` still naming that process makes a start in that window refuse
/// with "already running" about a service nobody can reach (M10 gate bug 7). So
/// a held lock whose recorded pid is gone is waited out briefly and the lock
/// retried; only a lock a live process still holds is [`ServerError::AlreadyRunning`].
fn take_lock(dir: &Path) -> Result<fs::File, ServerError> {
    let path = dir.join("service.lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&path)
        .map_err(|err| ServerError::io(&path, err))?;
    let deadline = std::time::Instant::now() + SHUTDOWN_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => {
                let running = read_record(dir);
                // Two cases are worth waiting out, and both are bounded by
                // `SHUTDOWN_WAIT`:
                //
                // * the record names a process that is gone, which is a service
                //   that was just killed and whose flock the kernel has not
                //   released yet (M10 gate bug 7);
                // * there is no record at all. Either the holder has taken the
                //   lock and not yet written its record, or this process has just
                //   released the same lock and macOS is still cleaning the vnode
                //   up — which reads as held for a moment although nobody holds
                //   it.
                //
                // The retry happens on the handle already open rather than by
                // reopening the file, so the wait cannot be defeated by a fresh
                // handle racing the same cleanup.
                let unclear = running
                    .as_ref()
                    .is_none_or(|record| !process_alive(record.pid));
                if unclear && std::time::Instant::now() < deadline {
                    std::thread::sleep(SHUTDOWN_POLL);
                    continue;
                }
                return Err(match running {
                    Some(record) if !process_alive(record.pid) => ServerError::ShuttingDown {
                        dir: dir.to_path_buf(),
                        port: Some(record.port),
                        pid: Some(record.pid),
                    },
                    Some(record) => ServerError::AlreadyRunning {
                        dir: dir.to_path_buf(),
                        port: Some(record.port),
                        pid: Some(record.pid),
                    },
                    // A lock nobody's record names and that nothing explains:
                    // it is either a service still starting or one whose record
                    // went away, and either way "try again in a moment" is the
                    // truth and "already running (pid ?)" is not.
                    None => ServerError::ShuttingDown {
                        dir: dir.to_path_buf(),
                        port: None,
                        pid: None,
                    },
                });
            }
            Err(fs::TryLockError::Error(err)) => return Err(ServerError::io(&path, err)),
        }
    }
}

/// The discovery record in `dir`, when one is there and parses.
///
/// A half-written or unreadable record is no record: the next start overwrites
/// it, and a reader that could not parse it cannot name a port anyway.
fn read_record(dir: &Path) -> Option<ServiceRecord> {
    let text = fs::read_to_string(dir.join("service.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// Whether the process `pid` is still there.
///
/// It is asked of the kernel with signal `0`, which checks for the process
/// without sending it anything. `libc` is not a dependency — the same reason
/// [`crate::service`] waves `fs::File::try_lock` instead of `flock` — so this
/// goes through the system `kill(1)`, at an absolute path so nothing planted on
/// `PATH` can decide whether a service is running. A machine with no `kill`, or
/// a `kill` that cannot tell, answers "still alive": a start that refused when
/// it could have taken over is a retry, while one that took over a live
/// service's directory is two services over one log.
fn process_alive(pid: u32) -> bool {
    let Some(program) = ["/bin/kill", "/usr/bin/kill"]
        .into_iter()
        .map(Path::new)
        .find(|path| path.is_file())
    else {
        return true;
    };
    // `kill -0 -- <pid>`: the `--` ends option parsing, so a pid is never read as
    // a signal, and the status says whether the process exists.
    match std::process::Command::new(program)
        .args(["-0", "--", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) => status.success(),
        Err(_) => true,
    }
}

/// Reads a token a previous start wrote, if it is usable.
///
/// An empty file is not a secret, so it counts as no token and is replaced; a
/// file that is there is re-asserted private before its contents are trusted.
fn read_token(path: &Path) -> Result<Option<String>, ServerError> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let token = text.trim().to_string();
            if token.is_empty() {
                return Ok(None);
            }
            set_private(path)?;
            Ok(Some(token))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(ServerError::io(path, err)),
    }
}

/// Creates `dir` and makes it private.
fn create_private_dir(dir: &Path) -> Result<(), ServerError> {
    fs::create_dir_all(dir).map_err(|err| ServerError::io(dir, err))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::Permissions::from_mode(0o700);
        fs::set_permissions(dir, mode).map_err(|err| ServerError::io(dir, err))?;
    }
    Ok(())
}

/// Replaces the bearer token in `dir` with a fresh one and answers it.
///
/// A running service reads the token file for each bearer it checks, so the old
/// token stops working at once; the CLI and the mods read the file per call.
///
/// # Errors
///
/// [`ServerError`] when randomness or the file is unavailable.
pub fn rotate_token(dir: &Path) -> Result<String, ServerError> {
    create_private_dir(dir)?;
    let token = random_hex(32)?;
    let temp = dir.join("token.new");
    write_private(&temp, token.as_bytes())?;
    let path = dir.join("token");
    fs::rename(&temp, &path).map_err(|err| ServerError::io(&path, err))?;
    Ok(token)
}

/// Writes `bytes` to `path`, creating it private and truncating it.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), ServerError> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|err| ServerError::io(path, err))?;
    file.write_all(bytes)
        .map_err(|err| ServerError::io(path, err))?;
    file.sync_all().map_err(|err| ServerError::io(path, err))?;
    set_private(path)
}

/// Re-asserts a private file mode.
fn set_private(path: &Path) -> Result<(), ServerError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::Permissions::from_mode(0o600);
        fs::set_permissions(path, mode).map_err(|err| ServerError::io(path, err))?;
    }
    let _ = path;
    Ok(())
}

/// `bytes` bytes of randomness, as lowercase hex.
///
/// `/dev/urandom` is the one source every unix has; the token guards a loopback
/// port, not a cipher, and it is 256 bits of it.
fn random_hex(bytes: usize) -> Result<String, ServerError> {
    let mut buffer = vec![0u8; bytes];
    let mut source = fs::File::open("/dev/urandom").map_err(|err| ServerError::Secret {
        reason: err.to_string(),
    })?;
    source
        .read_exact(&mut buffer)
        .map_err(|err| ServerError::Secret {
            reason: err.to_string(),
        })?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes * 2);
    for byte in buffer {
        text.push(char::from(HEX[usize::from(byte >> 4)]));
        text.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(text)
}

/// What the service tells the binary (and a client) about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInfo {
    /// The port the socket is bound to.
    pub port: u16,
    /// This start's identity.
    pub id: String,
    /// The service's version.
    pub version: String,
    /// The process that is serving.
    pub pid: u32,
    /// Where the bearer token is.
    pub token_path: PathBuf,
    /// Where the discovery record is.
    pub service_json: PathBuf,
}

/// Everything a service is started with.
#[derive(Debug, Clone)]
pub struct Config {
    /// The repository the service serves from the start, built from this
    /// config's own `engine`, `chat`, `terminal`, `agents`, `live`, `tick`,
    /// `hub` and `after_write`; empty for a service that is only told its
    /// repositories as they are registered ([`Config::service`]).
    pub repo: PathBuf,
    /// The state directory holding `service.json` and the token.
    pub state_dir: PathBuf,
    /// The loopback port to listen on; `0` picks a free one.
    pub port: u16,
    /// Who the service's actions act as.
    pub actor: shprd_core::event::Actor,
    /// A step to run after every action that appended an event.
    pub after_write: Option<AfterWrite>,
    /// The change counter the API and the tick share.
    ///
    /// Both write the one log, so both wake the one set of waiters: a task the
    /// tick started reaches an open page exactly as a task added through the API
    /// does.
    pub hub: crate::hub::Hub,
    /// The tick the service runs beside the API, when the binary supplies one.
    ///
    /// The service's job is to advance the world by itself, so this is what
    /// makes `shprd serve` more than an HTTP front end. A service prepared
    /// without it — every test that only drives the router — answers requests
    /// and advances nothing.
    pub tick: Option<TickConfig>,
    /// The home directory the settings routes read and write, when the caller
    /// resolved one.
    ///
    /// The binary resolves it once (`--home`, then `$SHPRD_HOME`, then `$HOME`)
    /// and a test passes its own, so the service never reads the environment to
    /// find it. `None` leaves the settings routes refusing.
    pub home: Option<PathBuf>,
    /// The prompts directory the API reads and writes, when the caller resolved
    /// one.
    ///
    /// The binary resolves it from the configuration root once
    /// (`$XDG_CONFIG_HOME`, else `<home>/.config`) and a test passes its own, so
    /// the service never reads `$XDG_CONFIG_HOME` itself.
    pub prompts_dir: Option<PathBuf>,
    /// The shipped data the settings checks read the harness table from, when
    /// the caller resolved one.
    ///
    /// The binary resolves `$SHPRD_DATA_DIR`, the person's overrides and the
    /// embedded copy into this once, so the service reads no directory variable
    /// of its own.
    pub data: Option<DataDir>,
    /// The `PATH` a program's own model listing runs with, when the caller
    /// resolved one.
    ///
    /// The roster's pickers ask a program for the models it runs, and a service
    /// that read `$PATH` itself would start whatever the environment it was
    /// launched with names. The binary passes the `PATH` it was started with;
    /// `None` leaves every listing off, so a service prepared by hand reads only
    /// the shipped catalogs.
    pub path_env: Option<String>,
    /// Where the graph's program is, as the binary found it.
    ///
    /// The binary locates dagr once ([`crate::graph::locate`]) and passes the
    /// answer across, so the service answers `GET /api/graph` without reading a
    /// `PATH` or a settings file of its own. `None` is a service nobody told,
    /// which the route says rather than pretending there is no dagr.
    pub dagr: Option<crate::graph::Dagr>,
    /// The binary's spawn and close, so the person's start, retry and stop
    /// actions reach an agent.
    ///
    /// It is the same two closures the tick's steps use: a start writes a brief,
    /// makes a worktree and opens a tab, a stop closes the space the agent runs
    /// in. A service started without them — every test that only drives the
    /// router — refuses those three actions and reads the log exactly the same.
    pub engine: Option<crate::engine::Engine>,
    /// What types a chat line into a space's agent, when the binary has a host.
    ///
    /// Typing into a pane is the host's verb, so the binary passes the same
    /// adapter it drives everywhere else ([`crate::ChatWriter`]). A service
    /// started without one answers `POST /api/chat` with a refusal rather than
    /// pretending the line went somewhere.
    pub chat: crate::chat::ChatHost,
    /// What the terminal socket watches and types through, when the binary has a
    /// host. A service started without one refuses `GET /api/terminal`.
    pub terminal: crate::terminal::TerminalPort,
    /// What starts a program in a new tab, when the binary has a host.
    ///
    /// "Start an agent" is a tab and a CLI, so the binary passes the adapter that
    /// owns the harness table and the host ([`crate::AgentOpener`]). A service
    /// started without one answers `POST /api/agents` with a refusal rather than
    /// pretending a tab exists.
    pub agents: crate::agents::Agents,
    /// The agents the host lists. A service started without one lists none.
    pub live: crate::live::LiveAgents,
    /// The home and data home the agent CLIs run with, when the binary resolved
    /// them.
    ///
    /// The binary passes the environment its launches will inherit, so the chat
    /// reads a CLI's own records where that CLI wrote them
    /// ([`shprd_agents::transcript::Roots`]) and never under the engine's
    /// `SHPRD_HOME`. `None` is a service nobody told, which the chat's route
    /// says rather than looking in the wrong directory.
    pub transcript_roots: Option<shprd_agents::transcript::Roots>,
    /// The updater (the check against GitHub and the auto-update), when the
    /// binary supplies one. Without it the updates routes answer the version
    /// alone and nothing checks.
    pub updates: Option<std::sync::Arc<crate::updates::Updates>>,
    /// The hostnames this service answers to besides loopback.
    ///
    /// The tunnel task adds its hostname here when a tunnel starts and removes it
    /// when it stops ([`shprd_remote::AllowedHosts`]); the gate reads the set on
    /// every request, and an unknown `Host` is a `421`. The default is loopback
    /// only, so a service nothing put on the internet answers to nothing else.
    pub allowed_hosts: shprd_remote::AllowedHosts,
    /// What makes a repository's slot when one is registered, when the binary
    /// supplies one. A service without it serves only [`Config::repo`].
    pub factory: Option<std::sync::Arc<dyn crate::repos::RepoFactory>>,
}

/// Told what a pass did, after it did it, for the caller's own output.
///
/// `shprd serve` uses it to say the run exists when the service was started
/// before `shprd run start`: the banner is printed once, so without a notice a
/// service started too early would look like an empty run for ever. The service
/// itself prints nothing; whoever wants to say something passes the words.
pub type PassNotice = std::sync::Arc<dyn Fn(&crate::tick::TickReport) + Send + Sync>;

/// How the service runs its tick.
#[derive(Clone)]
pub struct TickConfig {
    /// The worker one pass runs against.
    pub worker: std::sync::Arc<crate::tick::Worker>,
    /// How long to wait between passes.
    pub interval: std::time::Duration,
    /// How many tasks of this repository may run at once, for the startup line.
    pub max_running: u32,
    /// Told what every pass did, when the caller wants to say something about
    /// it.
    pub notice: Option<PassNotice>,
}

impl std::fmt::Debug for TickConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TickConfig")
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

impl Config {
    /// A config for `repo`, with the discovery files in `state_dir`.
    ///
    /// The hub it starts with touches `<state_dir>/changes`, so everything this
    /// service writes from then on is visible to a Herdr mod watching that
    /// folder. A caller that builds its own hub keeps its own file (or none).
    pub fn new(repo: impl Into<PathBuf>, state_dir: impl Into<PathBuf>) -> Self {
        let state_dir = state_dir.into();
        Self {
            repo: repo.into(),
            hub: crate::hub::Hub::touching(state_dir.clone()),
            state_dir,
            port: 0,
            actor: shprd_core::event::Actor::Human,
            after_write: None,
            tick: None,
            home: None,
            prompts_dir: None,
            data: None,
            path_env: None,
            dagr: None,
            engine: None,
            chat: crate::chat::ChatHost::new(),
            terminal: crate::terminal::TerminalPort::new(),
            agents: crate::agents::Agents::new(),
            live: crate::live::LiveAgents::new(),
            transcript_roots: None,
            updates: None,
            allowed_hosts: shprd_remote::AllowedHosts::loopback_only(),
            factory: None,
        }
    }

    /// A config for the one service every repository shares: no repository of
    /// its own, its repositories made by `factory` as they are registered.
    pub fn service(
        state_dir: impl Into<PathBuf>,
        factory: std::sync::Arc<dyn crate::repos::RepoFactory>,
    ) -> Self {
        let mut config = Self::new(PathBuf::new(), state_dir);
        config.factory = Some(factory);
        config
    }

    /// The names this service answers to, as a shared handle.
    ///
    /// The tunnel task keeps the handle and adds or removes its hostname; the
    /// running service reads the set on every request.
    pub fn allowed_hosts(&self) -> shprd_remote::AllowedHosts {
        self.allowed_hosts.clone()
    }
}

impl Service {
    /// The names this running service answers to, as a shared handle.
    pub fn allowed_hosts(&self) -> shprd_remote::AllowedHosts {
        self.registry.base().remote.hosts()
    }

    /// The repositories this service serves, and the way to add one.
    pub fn registry(&self) -> std::sync::Arc<crate::repos::Registry> {
        std::sync::Arc::clone(&self.registry)
    }
}

/// A service whose socket is bound and whose discovery files are written.
#[derive(Debug)]
pub struct Service {
    registry: std::sync::Arc<crate::repos::Registry>,
    files: ServiceFiles,
    listener: TcpListener,
    info: ServiceInfo,
    tick: Option<TickConfig>,
}

impl Service {
    /// Binds the listener and writes the discovery files.
    ///
    /// `service.json` records the port the kernel chose, so it is written after
    /// the bind, never before it.
    pub async fn start(config: Config) -> Result<Self, ServerError> {
        let address = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, config.port));
        let listener = TcpListener::bind(address)
            .await
            .map_err(|source| ServerError::Bind { address, source })?;
        let port = listener
            .local_addr()
            .map_err(ServerError::NoAddress)?
            .port();
        let has_repo = !config.repo.as_os_str().is_empty();
        let (files, base) = crate::api::Shared::prepare(
            &config.state_dir,
            port,
            &config.actor,
            // Everything the service reads from the machine was resolved by the
            // binary and carried here, so the service never consults the
            // environment for a path of its own.
            Paths {
                home: config.home.clone(),
                prompts_dir: config.prompts_dir.clone(),
                data: config.data.clone(),
                path_env: config.path_env.clone(),
                dagr: config.dagr.clone(),
                transcript_roots: config.transcript_roots.clone(),
                updates: config.updates.clone(),
                allowed_hosts: config.allowed_hosts.clone(),
            },
            has_repo.then_some(config.repo.as_path()),
        )?;
        let registry = crate::repos::Registry::new(base.clone(), config.factory.clone());
        if has_repo {
            // The repository the config names is served as the service always
            // served one: its pieces come from this config.
            let state = crate::api::AppState {
                repo: config.repo.clone(),
                hub: config.hub.clone(),
                after_write: config.after_write.clone(),
                engine: config.engine.clone(),
                chat: config.chat.clone(),
                terminal: config.terminal.clone(),
                agents: config.agents.clone(),
                live: config.live.clone(),
                ..base
            };
            registry.register_state(state, config.tick.clone());
        }
        let info = ServiceInfo {
            port,
            id: files.id().to_string(),
            version: VERSION.to_string(),
            pid: std::process::id(),
            token_path: files.token_path(),
            service_json: files.service_json_path(),
        };
        let tick = config.tick.clone();
        tracing::info!(port, id = %info.id, "shprd service listening on loopback");
        // The page is served from this same port. Saying whether this binary
        // embedded a build is the one thing a person opening it needs to know
        // when there is no app to see.
        if crate::web::built() {
            tracing::info!(port, "the web app is embedded");
        } else {
            tracing::warn!(
                port,
                "this build has no web app; run `npm ci && npm run build` in web/, then build shprd again"
            );
        }
        Ok(Self {
            registry,
            files,
            listener,
            info,
            tick,
        })
    }

    /// What the service tells the world about itself.
    pub fn info(&self) -> &ServiceInfo {
        &self.info
    }

    /// Serves until `shutdown` resolves, then removes `service.json`.
    ///
    /// The discovery file is removed on a clean shutdown only; a crashed service
    /// leaves it behind, and the next start overwrites it.
    pub async fn run(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), ServerError> {
        let tick = self.tick.clone();
        self.run_with_tick(shutdown, tick).await
    }

    /// Serves, running every repository's tick beside the API until `shutdown`.
    ///
    /// `tick` is the tick of the one repository a config named (a repository
    /// registered later brings its own). Each tick is one more task in the same
    /// runtime, so stopping the service stops them: a pass in flight finishes,
    /// and no pass starts after the shutdown resolves.
    pub async fn run_with_tick(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
        tick: Option<TickConfig>,
    ) -> Result<(), ServerError> {
        let Self {
            registry,
            files,
            listener,
            info,
            tick: _,
        } = self;
        // Writers outside this process — a program's ask hook, the CLI — append
        // to the same log. Watching its stamp is what wakes a long poll for an
        // ask raised that way, so a card arrives without waiting for a client
        // to poll the file.
        registry.start_ticks(tick);
        // The update check and the auto-update rule run beside the API.
        if let Some(updater) = registry.base().updates.clone() {
            tokio::spawn(updates_loop(std::sync::Arc::clone(&registry), updater));
        }
        // A tunnel that was on before a restart (a self-update's) comes back.
        {
            let state = registry.base().clone();
            tokio::spawn(async move { crate::tunnels::resume(&state).await });
        }
        // The peer address is the kernel's, and it is what every rate limit is
        // keyed on: `X-Forwarded-For` is a header a client writes, and is ignored
        // until the tunnel task decides when it may be trusted.
        let served = axum::serve(
            listener,
            registry
                .router()
                .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown({
            let registry = std::sync::Arc::clone(&registry);
            async move {
                shutdown.await;
                registry.close_polls();
            }
        })
        .await;
        registry.stop_all().await;
        // Whether the tunnel comes back on the next start is settled here, before
        // it is stopped: only the self-update's restart brings one back (NS7).
        crate::tunnels::settle_on_shutdown(registry.base());
        // The tunnel dies with the service: stopped here, so a Tailscale mapping
        // is removed too (a child process would also die with the runtime, but
        // `tailscale serve` outlives its command).
        registry.base().tunnels.shutdown().await;
        let removed = files.remove_record();
        tracing::info!(port = info.port, "shprd service stopped");
        served.map_err(ServerError::Serve)?;
        removed
    }
}

/// How often the updater looks at whether to check or upgrade. A check itself is
/// made at most once a day ([`crate::updates::CHECK_EVERY_MS`]); this only
/// catches the moment work stops, so a waiting upgrade is not left for a day.
const UPDATES_EVERY: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// The first look comes this long after the service starts, so a restart is not
/// also a request.
const UPDATES_FIRST: std::time::Duration = std::time::Duration::from_secs(30);

/// Runs [`crate::updates::Updates::pass`] on a timer until the service stops.
async fn updates_loop(
    registry: std::sync::Arc<crate::repos::Registry>,
    updater: std::sync::Arc<crate::updates::Updates>,
) {
    tokio::time::sleep(UPDATES_FIRST).await;
    loop {
        let (state, updater) = (registry.base().clone(), updater.clone());
        let repos = std::sync::Arc::clone(&registry);
        let _ = tokio::task::spawn_blocking(move || {
            let working = move || repos.any_working();
            updater.pass(
                &state.state_dir,
                state.home.as_deref(),
                &working,
                shprd_core::log::Clock::now_ms(&shprd_core::log::SystemClock),
            );
        })
        .await;
        tokio::time::sleep(UPDATES_EVERY).await;
    }
}

/// Publishes every log change a writer outside this process makes.
///
/// The log is re-read only when its stamp changes, so a quiet run costs a
/// `stat` per tick; the publish is what wakes long polls and sockets.
pub(crate) async fn watch_log(repo: std::path::PathBuf, hub: crate::hub::Hub) {
    let mut seen: Option<crate::ledger::Stamp> = None;
    let mut last = 0;
    loop {
        // The stat and the read are file work, so they run off the reactor.
        let watched = repo.clone();
        let read = tokio::task::spawn_blocking(move || {
            let current = crate::ledger::stamp(&watched).ok().flatten();
            let seq = (current != seen)
                .then(|| crate::ledger::last_seq(&watched).ok())
                .flatten();
            (current, seq)
        })
        .await;
        if let Ok((current, seq)) = read {
            seen = current;
            if let Some(seq) = seq
                && seq != last
            {
                // A smaller sequence is a new run's log after `run close`
                // archived the old one: announce it, or its changes stay silent
                // until it passes the old sequence (NS16).
                if seq < last {
                    hub.reset(seq);
                } else {
                    hub.publish(seq);
                }
                last = seq;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

/// Starts a service, serves it until `shutdown`, and reports what it was.
pub async fn serve(
    config: Config,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<ServiceInfo, ServerError> {
    let service = Service::start(config).await?;
    let info = service.info().clone();
    service.run(shutdown).await?;
    Ok(info)
}

/// Resolves when the process is asked to stop: `SIGINT` or `SIGTERM`.
///
/// The handlers are installed when this is *called*, not when the future is
/// first polled, so a caller that takes the future before it announces itself
/// (writes its record) can be signalled at once and still stop quietly rather
/// than die of the default action. It must be called inside a Tokio runtime.
pub fn shutdown_signal() -> impl Future<Output = ()> + Send + 'static {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let interrupt = signal(SignalKind::interrupt());
        let terminate = signal(SignalKind::terminate());
        async move {
            let wait = |listener: std::io::Result<tokio::signal::unix::Signal>,
                        name: &'static str| async move {
                match listener {
                    Ok(mut signal) => {
                        signal.recv().await;
                    }
                    Err(err) => {
                        tracing::warn!(%err, "could not listen for {name}");
                        std::future::pending::<()>().await;
                    }
                }
            };
            tokio::select! {
                _ = wait(interrupt, "SIGINT") => {}
                _ = wait(terminate, "SIGTERM") => {}
            }
        }
    }
    #[cfg(not(unix))]
    {
        async {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// NS30: a burst of writes does not project once per write. Before: 8
    /// concurrent writes ran the step 8 times (8 full loads); now the one
    /// running step goes round once more.
    #[test]
    fn a_burst_of_writes_projects_at_most_twice() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        let runs = std::sync::Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let go_rx = std::sync::Mutex::new(go_rx);
        let counted = runs.clone();
        let after = AfterWrite::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = entered_tx.send(());
            let _ = go_rx.lock().unwrap().recv();
        });
        let repo = PathBuf::from("/repo");
        let first = {
            let (after, repo) = (after.clone(), repo.clone());
            std::thread::spawn(move || after.call(&repo))
        };
        entered_rx.recv().unwrap();
        // The step is mid-projection: seven more writes arrive and return.
        for _ in 0..7 {
            after.call(&repo);
        }
        go_tx.send(()).unwrap();
        entered_rx.recv().unwrap();
        go_tx.send(()).unwrap();
        first.join().unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 2, "8 writes, 2 projections");
        // A later write projects again.
        let again = std::thread::spawn({
            let (after, repo) = (after.clone(), repo.clone());
            move || after.call(&repo)
        });
        entered_rx.recv().unwrap();
        go_tx.send(()).unwrap();
        again.join().unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    /// A write that arrives during the last pass is still projected: the final
    /// dirty check and the entry removal are one lock hold, so no write can
    /// land between them and be dropped.
    #[test]
    fn a_write_during_the_last_pass_is_still_projected() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        let runs = std::sync::Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let go_rx = std::sync::Mutex::new(go_rx);
        let counted = runs.clone();
        let after = AfterWrite::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = entered_tx.send(());
            let _ = go_rx.lock().unwrap().recv();
        });
        let repo = PathBuf::from("/repo");
        let first = {
            let (after, repo) = (after.clone(), repo.clone());
            std::thread::spawn(move || after.call(&repo))
        };
        entered_rx.recv().unwrap();
        // One write during the pass makes a second pass; a write during that
        // second (last) pass must make a third.
        after.call(&repo);
        go_tx.send(()).unwrap();
        entered_rx.recv().unwrap();
        after.call(&repo);
        go_tx.send(()).unwrap();
        entered_rx.recv().unwrap();
        go_tx.send(()).unwrap();
        first.join().unwrap();
        assert_eq!(
            runs.load(Ordering::SeqCst),
            3,
            "the last write is projected"
        );
        // Nothing is left marked busy: the next write starts its own pass.
        let again = std::thread::spawn({
            let (after, repo) = (after.clone(), repo.clone());
            move || after.call(&repo)
        });
        entered_rx.recv().unwrap();
        go_tx.send(()).unwrap();
        again.join().unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn a_token_is_made_once_and_kept_private() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first = ServiceFiles::prepare(dir.path()).expect("prepare");
        let token = first.token().to_string();
        let id = first.id().to_string();
        // A restart is the next start after this one stopped: it keeps the
        // token, and takes a new identity.
        drop(first);
        let second = ServiceFiles::prepare(dir.path()).expect("prepare again");
        assert_eq!(token, second.token(), "the token is reused");
        assert_eq!(second.token().len(), 64);
        assert_ne!(id, second.id(), "the identity is per start");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(second.token_path())
                .expect("token metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn the_record_names_the_user_key_file_but_never_carries_a_key() {
        let dir = tempfile::tempdir().expect("temp dir");
        let home = tempfile::tempdir().expect("home");
        let path = shprd_remote::user_key_file(home.path());
        shprd_remote::UserKey::new(&path)
            .renew()
            .expect("write a key");
        let key = shprd_remote::UserKey::new(&path).read().expect("the key");
        let files = ServiceFiles::prepare(dir.path())
            .expect("prepare")
            .with_user_key(&path);
        let record = files.write_record(4321).expect("write");
        assert_eq!(record.user_key, path.display().to_string());
        let text = fs::read_to_string(files.service_json_path()).expect("read");
        assert!(
            text.contains("user.key"),
            "the path is in the record: {text}"
        );
        assert!(!text.contains(&key), "the key itself never is");
        // A service with no home writes no field at all.
        drop(files);
        let bare = prepare_once_released(dir.path()).expect("prepare again");
        bare.write_record(4321).expect("write");
        let text = fs::read_to_string(bare.service_json_path()).expect("read");
        assert!(!text.contains("user_key"), "{text}");
    }

    #[test]
    fn the_record_round_trips_and_is_removed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let files = ServiceFiles::prepare(dir.path()).expect("prepare");
        let record = files.write_record(4321).expect("write");
        assert_eq!(record.port, 4321);
        assert_eq!(record.id, files.id());
        assert_eq!(record.version, VERSION);
        let text = fs::read_to_string(files.service_json_path()).expect("read record");
        let parsed: ServiceRecord = serde_json::from_str(&text).expect("parse record");
        assert_eq!(parsed, record);
        files.remove_record().expect("remove");
        assert!(!files.service_json_path().exists());
        files.remove_record().expect("removing twice is fine");
    }

    #[test]
    fn a_second_service_cannot_share_a_state_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first = ServiceFiles::prepare(dir.path()).expect("the first start takes the lock");
        // The lock-holder writes its record, as a start does after it binds: the
        // record is what names the process the second start refuses on.
        first.write_record(1234).expect("write the record");
        match ServiceFiles::prepare(dir.path()) {
            Err(ServerError::AlreadyRunning { dir: reported, .. }) => {
                assert_eq!(reported, dir.path());
            }
            Err(other) => panic!("expected AlreadyRunning, got {other}"),
            Ok(_) => panic!("a second service must not take a held state directory"),
        }
        // The first one still owns it, and dropping it frees it for the next.
        assert!(first.owns_record() || !first.service_json_path().exists());
        drop(first);
        prepare_once_released(dir.path()).expect("the lock is released when the service ends");
    }

    /// Prepares `dir` once a dropped service's lock is really free.
    ///
    /// Closing the lock holder's file frees its `flock` only when the last
    /// reference to the open file goes. A parallel test that spawns a child
    /// (`process_alive` runs `kill(1)`) forks while the holder's descriptor is
    /// open, and the child keeps the lock alive until it execs, a few
    /// milliseconds later. The record here names this test's own live pid, so
    /// [`take_lock`] rightly refuses at once instead of waiting: the refusal
    /// is correct, and what the test must do is wait for the release. It still
    /// fails if the lock is never released: the wait is bounded.
    fn prepare_once_released(dir: &Path) -> Result<ServiceFiles, ServerError> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match ServiceFiles::prepare(dir) {
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                other => return other,
            }
        }
    }

    #[test]
    fn a_record_naming_a_dead_process_is_not_a_reason_to_refuse_a_start() {
        // Bug 7 of the M10 gate: after `pkill -f "shprd serve"` a start within a
        // second or two was refused with "already running (pid 57685)" — the
        // flock is still held by the dying process, and `service.json` still
        // names it. The rule is to look at the process, not just the lock.
        let dir = tempfile::tempdir().expect("temp dir");
        let dead = dead_pid();
        let record = ServiceRecord {
            port: 59229,
            id: String::from("a-start-that-died"),
            pid: dead,
            version: VERSION.to_string(),
            root: String::new(),
            user_key: String::new(),
        };
        let path = dir.path().join("service.json");
        fs::write(
            &path,
            serde_json::to_string(&record).expect("serialize the record"),
        )
        .expect("write the stale record");

        // The lock the dying process still holds is modelled by holding it here
        // in the same process: the record is what says whose it is, and that pid
        // is gone, so the start waits the lock out instead of believing it.
        let held = take_lock_holding(dir.path());
        let started = std::thread::spawn({
            let dir = dir.path().to_path_buf();
            move || ServiceFiles::prepare(&dir)
        });
        std::thread::sleep(std::time::Duration::from_millis(120));
        drop(held);
        let taken = started.join().expect("the start finished");
        let taken = taken.expect("a start takes a directory whose service died");
        assert!(!taken.owns_record(), "the stale record is not this start's");
    }

    #[test]
    fn a_start_whose_service_is_still_shutting_down_says_so() {
        // The other half of bug 7: the process is gone and the lock has not been
        // released yet, so the message must say a stop is in flight rather than
        // claim a service is running. The wait is bounded, so the refusal comes.
        let dir = tempfile::tempdir().expect("temp dir");
        let record = ServiceRecord {
            port: 59229,
            id: String::from("a-start-that-is-dying"),
            pid: dead_pid(),
            version: VERSION.to_string(),
            root: String::new(),
            user_key: String::new(),
        };
        fs::write(
            dir.path().join("service.json"),
            serde_json::to_string(&record).expect("serialize the record"),
        )
        .expect("write the record");
        let held = take_lock_holding(dir.path());
        match ServiceFiles::prepare(dir.path()) {
            Err(ServerError::ShuttingDown {
                dir: reported, pid, ..
            }) => {
                assert_eq!(reported, dir.path());
                assert_eq!(pid, Some(record.pid));
            }
            Err(other) => panic!("expected ShuttingDown, got {other}"),
            Ok(_) => panic!("a held lock is not a free directory"),
        }
        drop(held);
        ServiceFiles::prepare(dir.path()).expect("once the lock is gone the start works");
    }

    #[test]
    fn a_record_naming_a_live_process_still_refuses_a_start() {
        // The guard on the takeover: a live pid is a service that is running, and
        // a start must not take its directory out from under it.
        let dir = tempfile::tempdir().expect("temp dir");
        let record = ServiceRecord {
            port: 4321,
            id: String::from("a-live-start"),
            pid: std::process::id(),
            version: VERSION.to_string(),
            root: String::new(),
            user_key: String::new(),
        };
        fs::write(
            dir.path().join("service.json"),
            serde_json::to_string(&record).expect("serialize the record"),
        )
        .expect("write the record");
        let held = take_lock_holding(dir.path());
        match ServiceFiles::prepare(dir.path()) {
            Err(ServerError::AlreadyRunning { pid, .. }) => {
                assert_eq!(pid, Some(record.pid), "the refusal names the live pid");
            }
            Err(other) => panic!("expected AlreadyRunning, got {other}"),
            Ok(_) => panic!("a live service's directory must not be taken"),
        }
        drop(held);
    }

    /// A pid no process has: the largest one plus one is not one the kernel
    /// hands out, and asking the kernel about it says so.
    fn dead_pid() -> u32 {
        // A pid this process cannot have (it is one process), so nothing here can
        // be mistaken for the live case.
        let candidate = std::process::id().wrapping_add(1_000_000) | 1;
        assert!(!process_alive(candidate), "{candidate} must look dead");
        candidate
    }

    /// Takes the state directory's lock, and answers the file holding it.
    fn take_lock_holding(dir: &Path) -> fs::File {
        let path = dir.join("service.lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        let file = options.open(&path).expect("open the lock file");
        file.try_lock().expect("take the lock");
        file
    }

    #[test]
    fn a_stop_only_removes_a_record_that_names_this_start() {
        let dir = tempfile::tempdir().expect("temp dir");
        let files = ServiceFiles::prepare(dir.path()).expect("prepare");
        files.write_record(1234).expect("write");
        // Another start takes the record over, as a second service would.
        let other = ServiceFiles::prepare(dir.path()).expect_err("the lock is held");
        assert!(matches!(other, ServerError::AlreadyRunning { .. }));

        // A record another process wrote is left alone.
        let text = serde_json::json!({
            "port": 9999, "id": "not-this-start", "pid": 1, "version": VERSION,
        });
        fs::write(files.service_json_path(), text.to_string()).expect("overwrite");
        assert!(!files.owns_record());
        files
            .remove_record()
            .expect("a foreign record is not a failure");
        assert!(
            files.service_json_path().exists(),
            "another service's record must survive this one's stop"
        );

        // Its own record goes.
        files.write_record(1234).expect("write again");
        assert!(files.owns_record());
        files.remove_record().expect("remove");
        assert!(!files.service_json_path().exists());
    }

    #[test]
    fn the_state_home_honours_the_xdg_setting_it_is_given() {
        // The production rule, with the environment's value handed in: no test
        // reads the process's own `$XDG_STATE_HOME`.
        let home = Path::new("/home/example");
        assert_eq!(
            state_dir(&state_home(home, None)),
            home.join(".local").join("state").join("shprd")
        );
        assert_eq!(
            state_dir(&state_home(home, Some(std::ffi::OsStr::new("/xdg/state")))),
            Path::new("/xdg/state").join("shprd")
        );
        assert_eq!(
            state_dir(&state_home(home, Some(std::ffi::OsStr::new("")))),
            home.join(".local").join("state").join("shprd"),
            "an empty setting is unset"
        );
    }

    #[tokio::test]
    async fn the_service_binds_loopback_and_removes_its_record_on_shutdown() {
        let state = tempfile::tempdir().expect("state dir");
        let repo = tempfile::tempdir().expect("repo");
        let config = Config::new(repo.path(), state.path());
        let service = Service::start(config).await.expect("start");
        let info = service.info().clone();
        assert!(info.port > 0);
        assert!(info.token_path.exists());
        assert!(info.service_json.exists());
        let record: ServiceRecord =
            serde_json::from_str(&fs::read_to_string(&info.service_json).expect("read"))
                .expect("parse");
        assert_eq!(record.port, info.port);
        assert_eq!(record.pid, std::process::id());
        service.run(async {}).await.expect("serve and stop");
        assert!(
            !info.service_json.exists(),
            "service.json is removed on a clean shutdown"
        );
    }

    #[test]
    fn each_repository_gets_its_own_state_directory_under_the_one_home() {
        let home = Path::new("/state");
        let one = repo_state_dir(home, Path::new("/work/shop"));
        let two = repo_state_dir(home, Path::new("/work/scratchpad"));
        let same_name = repo_state_dir(home, Path::new("/other/shop"));
        assert!(one.starts_with("/state/shprd/repos"), "{one:?}");
        assert_ne!(one, two);
        assert_ne!(one, same_name, "two folders of one name stay apart");
        assert_eq!(one, repo_state_dir(home, Path::new("/work/shop")));
        // A golden vector: the path-to-folder rule is a contract the docs name.
        assert_eq!(
            one.file_name().and_then(|n| n.to_str()),
            Some("shop-55b59e8ddb35f8b8")
        );
    }

    #[test]
    fn two_repositories_are_served_from_one_state_home_at_once() {
        let home = tempfile::tempdir().expect("home");
        let a = repo_state_dir(home.path(), Path::new("/work/a"));
        let b = repo_state_dir(home.path(), Path::new("/work/b"));
        let first = ServiceFiles::prepare(&a)
            .expect("the first repository's service")
            .with_root(Path::new("/work/a"));
        let second = ServiceFiles::prepare(&b)
            .expect("a second repository never needs the first one stopped")
            .with_root(Path::new("/work/b"));
        let one = first.write_record(1111).expect("write one");
        let two = second.write_record(2222).expect("write two");
        assert_eq!(one.root, "/work/a");
        assert_eq!(two.root, "/work/b");
        assert!(first.owns_record() && second.owns_record());
    }
}
