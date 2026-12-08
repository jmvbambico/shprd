//! Finding the agent CLIs on `PATH`, and probing their version and sign-in.
//!
//! A detection never trusts its own output: the version is a token scraped out
//! of `stdout`/`stderr`, and a probe's exit status is reduced to signed in,
//! signed out or unknown. Probe output is never logged, and no failure message
//! carries it, so a CLI that prints a token cannot leak it into a log.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::spec::{HarnessSpec, SigninOutput, Values, Vendor, render_args};

/// How long the version probe may run.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the sign-in probe may run.
const SIGNIN_TIMEOUT: Duration = Duration::from_secs(10);

/// How often a running probe is asked whether it has exited.
#[cfg(test)]
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// How long to wait before each retry of a spawn the kernel refused with
/// `ETXTBSY`, one delay per retry after the first attempt.
const BUSY_RETRY_DELAYS: [Duration; 4] = [
    Duration::from_millis(10),
    Duration::from_millis(20),
    Duration::from_millis(40),
    Duration::from_millis(80),
];

/// `ETXTBSY`, as the kernel reports it in [`io::Error::raw_os_error`].
#[cfg(unix)]
const ETXTBSY: i32 = 26;

/// The placeholder a sign-in probe may use for the model it depends on.
const MODEL_PLACEHOLDER: &str = "{model}";

/// Why a probe command produced no exit status.
///
/// Probe output is deliberately absent: a sign-in command may print a
/// credential, so a message carries the program name, never what it said.
#[derive(Debug, thiserror::Error)]
pub enum DetectError {
    /// The program could not be started.
    #[error("failed to run {program}: {source}")]
    Spawn {
        /// The program that failed to start.
        program: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The program was still running at the timeout and was killed.
    #[error("{program} did not finish within {timeout:?}")]
    Timeout {
        /// The program that timed out.
        program: PathBuf,
        /// The timeout it exceeded.
        timeout: Duration,
    },
    /// Waiting on the program failed.
    #[error("failed to wait for {program}: {source}")]
    Wait {
        /// The program that was being waited on.
        program: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },
}

/// Whether a CLI believes the user is signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignIn {
    /// The probe said so: exit 0, or the output its spec reads says so.
    SignedIn,
    /// The probe said the user is not signed in.
    SignedOut,
    /// The CLI cannot be asked, so the answer is unknown and the reason says why.
    Unknown(String),
}

/// The opening words of the reason a probe that ran out of time gives.
pub const TIMED_OUT: &str = "timed out";

/// The reason a CLI that is not on `PATH` gives.
pub const NOT_INSTALLED: &str = "not installed";

impl SignIn {
    /// Whether the probe ran out of time: an answer that says nothing about
    /// the CLI, and one a cache must not keep.
    pub fn timed_out(&self) -> bool {
        matches!(self, Self::Unknown(reason) if reason.starts_with(TIMED_OUT))
    }

    /// Whether the CLI may be chosen to take work: signed in, or installed and
    /// not proven signed out (unverified). A probe that timed out under load, a
    /// probe that needs a model nobody gave, or one killed by a signal says
    /// nothing about the account, so it must not remove the program.
    pub fn eligible(&self) -> bool {
        match self {
            Self::SignedIn => true,
            Self::SignedOut => false,
            Self::Unknown(reason) => reason != NOT_INSTALLED,
        }
    }
}

/// What one harness lookup found on this machine.
#[derive(Debug, Clone)]
pub struct Detection {
    /// The spec id, e.g. `claude`.
    pub id: String,
    /// The human-readable name, e.g. `Claude Code`.
    pub name: String,
    /// The vendor that ships the CLI.
    pub vendor: Vendor,
    /// The resolved binary, or [`None`] when it is not installed.
    pub binary: Option<PathBuf>,
    /// The CLI version, when one could be scraped out of its output.
    pub version: Option<String>,
    /// Whether the user is signed in.
    pub signin: SignIn,
}

/// The spec name of a vendor, as it appears in the TOML files.
pub fn vendor_name(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Anthropic => "anthropic",
        Vendor::Openai => "openai",
        Vendor::Google => "google",
        Vendor::Opencode => "opencode",
        Vendor::Kilo => "kilo",
        Vendor::Pi => "pi",
    }
}

/// The first executable file called `name` in the `:`-separated `path_env`.
///
/// An empty entry means the current directory, as it does for the shell.
pub fn find_binary(name: &str, path_env: &str) -> Option<PathBuf> {
    std::env::split_paths(path_env)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

/// Whether `path` is a regular file this user may execute.
fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Spawns `command`, retrying the few times the kernel may refuse with
/// `ETXTBSY`.
///
/// `execve` fails with `ETXTBSY`, which std reports as
/// [`io::ErrorKind::ExecutableFileBusy`], while any process still holds a
/// descriptor open for writing on the file being executed, even one it merely
/// inherited and never writes to. A probe binary that was just written, or a
/// sibling thread's child that briefly inherited such a descriptor, can leave a
/// spawn refused for a few milliseconds, so that one error is retried with a
/// short backoff. Any other error is returned at once, and so is `ETXTBSY` once
/// the retries are spent.
///
/// This mirrors the retry in `shprd_core::spawn`, which this crate cannot
/// share: `shprd-agents` deliberately does not depend on the event model.
fn spawn_retrying_busy(command: &mut Command) -> io::Result<Child> {
    retry_busy(|| command.spawn())
}

/// Runs `attempt` until it no longer fails with `ETXTBSY`.
fn retry_busy<T>(mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut backoffs = BUSY_RETRY_DELAYS.iter();
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(error) => {
                if !is_text_file_busy(&error) {
                    return Err(error);
                }
                match backoffs.next() {
                    Some(backoff) => thread::sleep(*backoff),
                    None => return Err(error),
                }
            }
        }
    }
}

/// Whether `error` is the kernel refusing to execute a file that is open for
/// writing.
fn is_text_file_busy(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::ExecutableFileBusy {
        return true;
    }
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(ETXTBSY)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Runs `program` with `args` and a timeout, and returns what it printed.
///
/// `env` starts from the current process environment: a [`Some`] entry sets a
/// variable and a [`None`] entry removes one. The child's stdin is `/dev/null`
/// so a CLI that asks a question fails instead of hanging. At `timeout` the
/// probe and the whole process group it leads are killed, so a CLI that started
/// children of its own leaves nothing running. Output is captured for the
/// caller and never logged.
pub fn run_with_timeout(
    program: &Path,
    args: &[String],
    env: &[(String, Option<String>)],
    timeout: Duration,
) -> Result<Output, DetectError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }

    // The probe leads its own process group, so a timeout can take down the
    // children a CLI started for itself as well as the CLI.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }

    let mut child = spawn_retrying_busy(&mut command).map_err(|source| DetectError::Spawn {
        program: program.to_owned(),
        source,
    })?;
    // The pipes are drained while the probe runs: a listing larger than the
    // pipe's buffer (codex's model catalog is a quarter of a megabyte) would
    // otherwise block the child on its own write and read as a timeout. The
    // readers fill shared buffers, so a descendant that outlives the probe and
    // holds a pipe costs nothing already written (NA29).
    let out = shprd_core::spawn::Capture::start(child.stdout.take());
    let err = shprd_core::spawn::Capture::start(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = match shprd_core::spawn::wait_until(&mut child, deadline) {
        Ok(Some(status)) => status,
        Ok(None) => {
            kill(&mut child);
            return Err(DetectError::Timeout {
                program: program.to_owned(),
                timeout,
            });
        }
        Err(source) => {
            kill(&mut child);
            return Err(DetectError::Wait {
                program: program.to_owned(),
                source,
            });
        }
    };
    // A descendant may still hold a pipe: wait a short while for the close,
    // then take what was written and go on without waiting for EOF. The group
    // is killed so the descendant (and its reader thread) does not linger.
    let grace = Instant::now() + DRAIN_GRACE;
    let closed = out.wait_closed(grace) & err.wait_closed(grace);
    if !closed {
        #[cfg(unix)]
        let _group_signalled = kill_group(child.id());
    }
    Ok(Output {
        status,
        stdout: out.take(),
        stderr: err.take(),
    })
}

/// How long a probe waits for its pipes to close after the child has exited.
const DRAIN_GRACE: Duration = Duration::from_millis(500);

/// Kills a probe that timed out or failed, and every process it started, then
/// reaps it.
///
/// The child leads its own process group (see [`run_with_timeout`]), so a group
/// kill reaches the grandchildren too: a CLI that shelled out to its own child
/// would otherwise leave it running after the probe is gone. `libc` is not a
/// dependency, so the group is signalled with `kill -KILL -- -<pgid>`.
fn kill(child: &mut std::process::Child) {
    // A group kill that fails is not fatal: the direct child kill and the reap
    // below always run, so at worst the probe's grandchildren outlive it.
    #[cfg(unix)]
    let _group_signalled = kill_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// The absolute path of the system `kill`, when one of its standard locations
/// exists.
///
/// It is never resolved through `PATH`: a `kill` planted earlier on the path
/// would run arbitrary code during timeout cleanup, in every process shprd
/// probes.
#[cfg(unix)]
fn kill_program() -> Option<&'static Path> {
    ["/bin/kill", "/usr/bin/kill"]
        .into_iter()
        .map(Path::new)
        .find(|path| path.is_file())
}

/// Kill the process group led by `leader`, ignoring a group that is already
/// gone.
///
/// The target is `--`-separated from the signal because procps-ng `kill` on
/// Linux parses a leading `-` as another option and never sees the negative
/// process-group id; `--` ends option parsing so `-<pgid>` is read as the
/// operand it is. macOS `kill` accepts the form either way.
///
/// Returns whether `kill` ran and reported success. A machine with no absolute
/// `kill`, a `kill` that refuses the argument and a group that is already gone
/// all return `false`: the direct child is still killed by [`kill`], so only
/// the grandchildren outlive the probe.
#[cfg(unix)]
fn kill_group(leader: u32) -> bool {
    let Some(program) = kill_program() else {
        return false;
    };
    let group = format!("-{leader}");
    let mut command = Command::new(program);
    command
        .args(["-KILL", "--", group.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    retry_busy(|| command.status()).is_ok_and(|status| status.success())
}

/// Runs `program args` and reports why it did not start cleanly.
///
/// `Ok` when it ran and exited 0; otherwise the first non-empty line of what it
/// said (a `dyld: Library not loaded` line, say), or the reason it could not be
/// started, so a person sees the real cause rather than "version unknown". The
/// line is for a doctor page, never a log: it is only what a version command
/// prints.
pub fn preflight_probe(
    program: &Path,
    args: &[String],
    env: &[(String, Option<String>)],
    timeout: Duration,
) -> Result<(), String> {
    let output = match run_with_timeout(program, args, env, timeout) {
        Ok(output) => output,
        Err(error) => return Err(error.to_string()),
    };
    if output.status.success() {
        return Ok(());
    }
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no output");
    Err(format!("exited {}: {line}", exit_word(&output.status)))
}

/// An exit status as a short word: its code, or the signal that ended it.
fn exit_word(status: &std::process::ExitStatus) -> String {
    if let Some(code) = status.code() {
        return code.to_string();
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = status.signal() {
            return format!("signal {signal}");
        }
    }
    "unknown".to_owned()
}

/// The version probe's budget, for callers outside this module.
pub const PREFLIGHT_TIMEOUT: Duration = VERSION_TIMEOUT;

/// The vision table, `data/models/vision.toml`, compiled in.
#[derive(Debug, serde::Deserialize)]
struct VisionTable {
    #[serde(default)]
    vision_words: Vec<String>,
    #[serde(default)]
    sees: Vec<String>,
    #[serde(default)]
    blind: Vec<String>,
}

/// The parsed table; an unreadable one is empty (every model unknown).
fn vision_table() -> &'static VisionTable {
    static TABLE: std::sync::OnceLock<VisionTable> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        toml::from_str(include_str!("../../../data/models/vision.toml")).unwrap_or(VisionTable {
            vision_words: Vec::new(),
            sees: Vec::new(),
            blind: Vec::new(),
        })
    })
}

/// Whether a model can read images: `Some(true)`, `Some(false)`, or [`None`]
/// when nothing here knows.
///
/// A name-based table (`data/models/vision.toml`), for a model no catalog
/// column answers for ([`crate::models::CatalogModel::images`] is read first by
/// a caller that has the catalog). It is deliberately short: an unlisted model
/// is unknown, never guessed.
pub fn model_reads_images(model: &str) -> Option<bool> {
    let table = vision_table();
    let name = model.to_ascii_lowercase();
    let words: Vec<&str> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    // A vision variant of a text family (`kimi-k2-vl`, `glm-4.6v`) breaks the
    // family's rule: say nothing rather than guess.
    let digit_v = |w: &&str| {
        w.len() > 1 && w.ends_with('v') && w[..w.len() - 1].chars().all(|c| c.is_ascii_digit())
    };
    if words.iter().any(digit_v)
        || table
            .vision_words
            .iter()
            .any(|w| words.contains(&w.as_str()))
    {
        return None;
    }
    // A family name matches whole words only: `gpt-5` is the words `gpt`, `5`,
    // so it never matches inside a longer, unrelated word.
    let has = |family: &String| {
        let parts: Vec<&str> = family.split('-').collect();
        words.windows(parts.len()).any(|w| w == parts.as_slice())
    };
    if table.sees.iter().any(has) {
        Some(true)
    } else if table.blind.iter().any(has) {
        Some(false)
    } else {
        None
    }
}

/// Runs the version probe and scrapes a version number out of its output.
fn detect_version(
    binary: &Path,
    args: &[String],
    env: &[(String, Option<String>)],
    timeout: Duration,
) -> Option<String> {
    let output = run_with_timeout(binary, args, env, timeout).ok()?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    first_version(&text)
}

/// The first `major.minor[.patch]` number in `text`, as a token boundary allows.
fn first_version(text: &str) -> Option<String> {
    text.split_whitespace()
        .find_map(version_in)
        .map(str::to_owned)
}

/// The first version number embedded in one whitespace-delimited token.
///
/// The number has to start and end on a boundary, so a longer dotted run like
/// `1.2.3.4` is rejected rather than truncated.
fn version_in(token: &str) -> Option<&str> {
    let bytes = token.as_bytes();
    for start in 0..bytes.len() {
        if !bytes[start].is_ascii_digit() {
            continue;
        }
        if start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
            continue;
        }
        if let Some(end) = version_end(bytes, start) {
            return token.get(start..end);
        }
    }
    None
}

/// The end index of a `major.minor[.patch]` number starting at `start`.
fn version_end(bytes: &[u8], start: usize) -> Option<usize> {
    let after_major = skip_digits(bytes, start);
    if after_major == start || bytes.get(after_major) != Some(&b'.') {
        return None;
    }
    let after_minor = skip_digits(bytes, after_major + 1);
    if after_minor == after_major + 1 {
        return None;
    }
    let mut end = after_minor;
    if bytes.get(end) == Some(&b'.') {
        let after_patch = skip_digits(bytes, end + 1);
        if after_patch > end + 1 {
            end = after_patch;
        }
    }
    match bytes.get(end) {
        Some(b'.') => None,
        Some(byte) if byte.is_ascii_digit() => None,
        _ => Some(end),
    }
}

/// The index of the first non-digit at or after `start`.
fn skip_digits(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    index
}

/// Runs the spec's sign-in probe and reduces its exit status to a [`SignIn`].
fn detect_signin(
    spec: &HarnessSpec,
    binary: &Path,
    env: &[(String, Option<String>)],
    model: Option<&str>,
    timeout: Duration,
) -> SignIn {
    let Some(args) = &spec.detect.signin_args else {
        return SignIn::Unknown("no probe".to_owned());
    };
    if model.is_none() && args.iter().any(|arg| arg.contains(MODEL_PLACEHOLDER)) {
        return SignIn::Unknown("needs a model".to_owned());
    }
    let values = Values {
        model: model.map(str::to_owned),
        ..Values::default()
    };
    let args = match render_args(args, &values) {
        Ok(args) => args,
        Err(error) => return SignIn::Unknown(error.to_string()),
    };
    match run_with_timeout(binary, &args, env, timeout) {
        Ok(output) => read_signin(spec.detect.signin_output, &output),
        Err(error @ DetectError::Timeout { .. }) => {
            SignIn::Unknown(format!("{TIMED_OUT}: {error}"))
        }
        Err(error) => SignIn::Unknown(error.to_string()),
    }
}

/// What a finished sign-in probe says, read the way its spec says.
///
/// A probe killed by a signal (a crash, an OOM kill, a person's Ctrl-C) never
/// answered, so it is [`SignIn::Unknown`] whatever the spec reads.
fn read_signin(how: SigninOutput, output: &Output) -> SignIn {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = output.status.signal() {
            return SignIn::Unknown(format!("the probe was killed by signal {signal}"));
        }
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    match how {
        SigninOutput::ExitCode if output.status.success() => SignIn::SignedIn,
        SigninOutput::ExitCode => {
            // A non-zero exit is "signed out" only when the CLI says so: a
            // usage error (2), a missing command (127), a crash or a config
            // problem exits non-zero too, and says nothing about the account.
            let stderr = String::from_utf8_lossy(&output.stderr);
            if output.status.code() == Some(1) && says_signed_out(&format!("{stdout}\n{stderr}")) {
                SignIn::SignedOut
            } else {
                SignIn::Unknown(format!(
                    "the probe exited with {} without saying the account is signed out",
                    output
                        .status
                        .code()
                        .map_or_else(|| String::from("no status"), |code| code.to_string())
                ))
            }
        }
        SigninOutput::PiJson => pi_signin(&stdout),
        SigninOutput::ProviderList => {
            // The box is drawn on stdout by 1.x; stderr is read too, so a build
            // that moves it is still read.
            let stderr = String::from_utf8_lossy(&output.stderr);
            provider_list_signin(&format!("{stdout}\n{stderr}"))
        }
    }
}

/// Whether a probe's words say the account is signed out: `claude auth status`
/// prints `"loggedIn": false`, `codex login status` prints "Not logged in",
/// `agy models` prints "Error: Please sign in to view available models.".
fn says_signed_out(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    let squeezed: String = lowered.split_whitespace().collect();
    squeezed.contains("\"loggedin\":false")
        || [
            "not logged in",
            "not signed in",
            "logged out",
            "not authenticated",
            "no credentials",
            "login required",
            "please sign in",
        ]
        .iter()
        .any(|phrase| lowered.contains(phrase))
}

/// `pi auth check --json`: `{"status":"ready"|"not_ready"|"invalid", ...}`
/// (1.4.0's `checkProviderAuth`). `invalid` is pi's own state being unreadable,
/// which says nothing about the account; anything else unreadable is unknown.
pub fn pi_signin(stdout: &str) -> SignIn {
    let status = stdout.lines().rev().find_map(|line| {
        serde_json::from_str::<serde_json::Value>(line.trim())
            .ok()
            .and_then(|value| value.get("status")?.as_str().map(str::to_owned))
    });
    match status.as_deref() {
        Some("ready") => SignIn::SignedIn,
        Some("not_ready") => SignIn::SignedOut,
        Some(other) => SignIn::Unknown(format!("pi says its auth state is {other}")),
        None => SignIn::Unknown(String::from("pi's auth check printed no status")),
    }
}

/// `opencode auth list` / `kilo auth list`: signed in when the stored
/// credentials or the provider environment variables number more than zero,
/// signed out when every count it prints is zero. No count at all is a listing
/// this does not know, so it is unknown rather than guessed.
pub fn provider_list_signin(text: &str) -> SignIn {
    let mut counts = Vec::new();
    for line in text.lines() {
        let words: Vec<&str> = line
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect();
        for pair in words.windows(2) {
            let Ok(count) = pair[0].parse::<u64>() else {
                continue;
            };
            if matches!(pair[1], "credential" | "credentials" | "environment") {
                counts.push(count);
            }
        }
    }
    if counts.is_empty() {
        SignIn::Unknown(String::from("the provider list printed no count"))
    } else if counts.iter().any(|count| *count > 0) {
        SignIn::SignedIn
    } else {
        SignIn::SignedOut
    }
}

/// Detects one harness: where its binary is, its version and its sign-in state.
///
/// `model` is only needed by a sign-in probe whose answer depends on the model
/// (see [`DetectSpec::signin_args`](crate::spec::DetectSpec::signin_args)); the
/// other probes run whatever it is.
pub fn detect(
    spec: &HarnessSpec,
    path_env: &str,
    env: &[(String, Option<String>)],
    model: Option<&str>,
) -> Detection {
    detect_with(spec, path_env, env, model, ProbeTimeouts::default())
}

/// How long each detection probe may run before it is killed.
#[derive(Debug, Clone, Copy)]
struct ProbeTimeouts {
    /// The version probe.
    version: Duration,
    /// The sign-in probe.
    signin: Duration,
}

impl Default for ProbeTimeouts {
    fn default() -> Self {
        Self {
            version: VERSION_TIMEOUT,
            signin: SIGNIN_TIMEOUT,
        }
    }
}

/// [`detect`] with the probe timeouts injected, so a test is not at the mercy of
/// machine load.
fn detect_with(
    spec: &HarnessSpec,
    path_env: &str,
    env: &[(String, Option<String>)],
    model: Option<&str>,
    timeouts: ProbeTimeouts,
) -> Detection {
    let binary = find_binary(&spec.detect.binary, path_env);
    let Some(binary) = binary else {
        return Detection {
            id: spec.id.clone(),
            name: spec.name.clone(),
            vendor: spec.vendor,
            binary: None,
            version: None,
            signin: SignIn::Unknown(NOT_INSTALLED.to_owned()),
        };
    };
    let version = detect_version(&binary, &spec.detect.version_args, env, timeouts.version);
    let signin = detect_signin(spec, &binary, env, model, timeouts.signin);
    Detection {
        id: spec.id.clone(),
        name: spec.name.clone(),
        vendor: spec.vendor,
        binary: Some(binary),
        version,
        signin,
    }
}

/// Detects every spec, probing them in parallel because each CLI is a process
/// launch and they do not depend on one another.
///
/// `models` maps a spec id to the model to probe with, for a CLI whose sign-in
/// state depends on the model.
pub fn detect_all(
    specs: &[HarnessSpec],
    path_env: &str,
    env: &[(String, Option<String>)],
    models: &BTreeMap<String, String>,
) -> Vec<Detection> {
    detect_all_with(specs, path_env, env, models, ProbeTimeouts::default())
}

/// [`detect_all`] with the probe timeouts injected.
fn detect_all_with(
    specs: &[HarnessSpec],
    path_env: &str,
    env: &[(String, Option<String>)],
    models: &BTreeMap<String, String>,
    timeouts: ProbeTimeouts,
) -> Vec<Detection> {
    thread::scope(|scope| {
        let handles: Vec<_> = specs
            .iter()
            .map(|spec| {
                let model = models.get(&spec.id).map(String::as_str);
                scope.spawn(move || detect_with(spec, path_env, env, model, timeouts))
            })
            .collect();
        handles
            .into_iter()
            .zip(specs)
            .map(|(handle, spec)| {
                // A probe that panicked stays on the roster, saying so, rather
                // than vanishing from it without a word.
                handle.join().unwrap_or_else(|_| Detection {
                    id: spec.id.clone(),
                    name: spec.name.clone(),
                    vendor: spec.vendor,
                    binary: None,
                    version: None,
                    signin: SignIn::Unknown("the detection probe crashed".to_owned()),
                })
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    /// Timeouts far beyond any load, so a slow fake still answers. The hang test
    /// uses its own short one.
    fn patient() -> ProbeTimeouts {
        ProbeTimeouts {
            version: Duration::from_secs(120),
            signin: Duration::from_secs(120),
        }
    }

    /// Codex's catalog is a quarter of a megabyte: a probe that does not drain its
    /// pipes blocks the child on its write and reads as a timeout.
    #[test]
    fn a_listing_larger_than_the_pipe_buffer_is_read_whole() {
        let out = run_with_timeout(
            Path::new("/bin/sh"),
            &[
                "-c".to_owned(),
                "head -c 300000 /dev/zero | tr '\\0' x; echo done >&2".to_owned(),
            ],
            &[],
            Duration::from_secs(10),
        )
        .unwrap_or_else(|error| panic!("the listing is read: {error}"));
        assert_eq!(out.stdout.len(), 300_000);
        assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), "done");
    }

    #[test]
    fn a_busy_spawn_is_retried_until_it_succeeds() {
        let mut attempts = 0;
        let outcome = retry_busy(|| {
            attempts += 1;
            if attempts < 3 {
                Err(io::Error::from_raw_os_error(26))
            } else {
                Ok("ran")
            }
        });
        assert_eq!(outcome.unwrap_or_default(), "ran");
        assert_eq!(attempts, 3, "two busy refusals, then the run");
    }

    #[test]
    fn a_spawn_that_stays_busy_returns_the_last_busy_error() {
        let mut attempts = 0;
        let outcome: io::Result<()> = retry_busy(|| {
            attempts += 1;
            Err(io::Error::from_raw_os_error(26))
        });
        assert_eq!(
            outcome.err().and_then(|error| error.raw_os_error()),
            Some(26),
            "the error the kernel reported is passed through"
        );
        assert_eq!(
            attempts,
            BUSY_RETRY_DELAYS.len() + 1,
            "one attempt plus one per backoff"
        );
    }

    #[test]
    fn another_error_is_not_retried() {
        let mut attempts = 0;
        let outcome: io::Result<()> = retry_busy(|| {
            attempts += 1;
            Err(io::Error::from(io::ErrorKind::NotFound))
        });
        assert_eq!(
            outcome.err().map(|error| error.kind()),
            Some(io::ErrorKind::NotFound)
        );
        assert_eq!(attempts, 1, "only a busy file is worth retrying");
    }

    #[test]
    fn preflight_names_the_first_error_line() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        write_script(
            dir.path(),
            "broken",
            "echo 'dyld[1]: Library not loaded: libfoo' >&2\necho more >&2\nexit 134",
        );
        let outcome = preflight_probe(
            &dir.path().join("broken"),
            &["--version".to_owned()],
            &[],
            Duration::from_secs(5),
        );
        let Err(err) = outcome else {
            panic!("a crashing probe must fail");
        };
        assert!(err.contains("Library not loaded"), "{err}");
        assert!(err.contains("134"), "{err}");
        write_script(dir.path(), "fine", "echo 1.0.0");
        assert!(
            preflight_probe(&dir.path().join("fine"), &[], &[], Duration::from_secs(5)).is_ok()
        );
        assert!(
            preflight_probe(&dir.path().join("gone"), &[], &[], Duration::from_secs(5)).is_err()
        );
    }

    #[test]
    fn image_reading_is_known_only_for_listed_models() {
        assert_eq!(model_reads_images("claude-opus"), Some(true));
        assert_eq!(model_reads_images("DeepSeek-V4"), Some(false));
        assert_eq!(model_reads_images("mystery-1"), None);
        assert_eq!(model_reads_images("kimi-k2-vl"), None);
        // NA24: a vision model inside a blind family is not withheld from.
        assert_eq!(model_reads_images("glm-4.6v"), None);
        assert_eq!(model_reads_images("kimi-k2.5"), Some(true));
        assert_eq!(model_reads_images("kimi-k2-instruct"), Some(false));
        assert_eq!(model_reads_images("gpt-5.2-codex"), Some(true));
        assert_eq!(model_reads_images("glm-5"), Some(false));
        // Whole words only: a name that merely contains a family is unknown.
        assert_eq!(model_reads_images("englmx-1"), None);
        assert_eq!(model_reads_images("minimaxed-model"), None);
    }

    /// A script interactive shell can run, standing in for a real agent CLI.
    fn write_script(dir: &Path, name: &str, body: &str) {
        crate::scripted::write_executable(&dir.join(name), &format!("#!/bin/sh\n{body}\n"));
    }

    /// A spec whose `[detect]` block and templates the caller chooses.
    fn spec(binary: &str, version_args: &str, signin_args: &str) -> HarnessSpec {
        let text = format!(
            r#"
id = "{binary}"
name = "Fake {binary}"
vendor = "pi"
verified_version = "1.0.0"
dry_patterns = []

[detect]
binary = "{binary}"
version_args = {version_args}
signin_hint = "fake sign in"
signin_args = {signin_args}

[launch]
interactive = ["{binary}"]
model_args = ["--model", "{{model}}"]
verified = false

[models]

[records]
kind = "jsonl"
location = "~/.fake/{{session}}.jsonl"
errors = "error"
verified = true

[quota]
source = "none"

[skills]
home_dirs = []
project_dirs = []
"#
        );
        match toml::from_str::<HarnessSpec>(&text) {
            Ok(spec) => spec,
            Err(error) => panic!("fixture should parse: {error}"),
        }
    }

    /// The `PATH` value that points only at `dir`, so the host's real CLIs stay
    /// out of the test.
    fn path_of(dir: &Path) -> String {
        dir.display().to_string()
    }

    #[test]
    fn finds_the_binary_on_the_path() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        write_script(dir.path(), "fake", "exit 0");
        let found = find_binary("fake", &path_of(dir.path()));
        assert_eq!(found, Some(dir.path().join("fake")));
        assert_eq!(find_binary("missing", &path_of(dir.path())), None);
    }

    #[test]
    fn skips_a_file_that_is_not_executable() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        if let Err(error) = fs::write(dir.path().join("fake"), "not a program") {
            panic!("writing fake failed: {error}");
        }
        assert_eq!(find_binary("fake", &path_of(dir.path())), None);
    }

    #[test]
    fn detects_version_and_a_signed_in_cli() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        write_script(
            dir.path(),
            "fake",
            "case \"$1\" in\n  --version) echo 'fake 1.2.3' ;;\n  auth) exit 0 ;;\nesac",
        );
        let spec = spec("fake", r#"["--version"]"#, r#"["auth", "status"]"#);
        let found = detect_with(&spec, &path_of(dir.path()), &[], None, patient());
        assert_eq!(found.binary, Some(dir.path().join("fake")));
        assert_eq!(found.version.as_deref(), Some("1.2.3"));
        assert_eq!(found.signin, SignIn::SignedIn);
        assert_eq!(found.vendor, Vendor::Pi);
    }

    /// The shipped Antigravity spec against a stand-in `agy` that answers like
    /// 1.5.25: `--version` prints the version, `models` lists the catalog when
    /// signed in and refuses with exit 1 and its own words when not.
    #[test]
    fn the_shipped_antigravity_spec_detects_a_stand_in_agy() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        let agy = crate::spec::load_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/harness"),
        )
        .ok()
        .and_then(|specs| specs.into_iter().find(|spec| spec.id == "antigravity"))
        .unwrap_or_else(|| panic!("the antigravity spec ships"));
        write_script(
            dir.path(),
            "agy",
            "case \"$1\" in\n  --version) echo '1.5.25' ;;\n  models) echo 'gemini-4-hydrogen-high\tGemini 4 Hydrogen (High)' ;;\nesac",
        );
        let found = detect_with(&agy, &path_of(dir.path()), &[], None, patient());
        assert_eq!(found.binary, Some(dir.path().join("agy")));
        assert_eq!(found.version.as_deref(), Some("1.5.25"));
        assert_eq!(found.signin, SignIn::SignedIn);
        assert_eq!(found.vendor, Vendor::Google);
        assert_eq!(vendor_name(found.vendor), "google");

        write_script(
            dir.path(),
            "agy",
            "case \"$1\" in\n  --version) echo '1.5.25' ;;\n  models) echo 'Error: Please sign in to view available models. Launch the CLI without arguments to sign in.' >&2; exit 1 ;;\nesac",
        );
        let out = detect_with(&agy, &path_of(dir.path()), &[], None, patient());
        assert_eq!(out.signin, SignIn::SignedOut);

        let none = detect_with(&agy, "/nonexistent", &[], None, patient());
        assert_eq!(none.binary, None);
    }

    #[test]
    fn detects_a_signed_out_cli() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        write_script(
            dir.path(),
            "fake",
            "case \"$1\" in\n  auth) echo '{\"loggedIn\": false}'; exit 1 ;;\nesac",
        );
        let spec = spec("fake", r#"["--version"]"#, r#"["auth", "status"]"#);
        let found = detect_with(&spec, &path_of(dir.path()), &[], None, patient());
        assert_eq!(found.version, None);
        assert_eq!(found.signin, SignIn::SignedOut);
    }

    /// A53: a bare non-zero exit, or one that is a usage error, is not proof of
    /// a signed-out account.
    #[test]
    fn a_failing_probe_that_does_not_say_signed_out_is_unknown() {
        for body in [
            "exit 1",
            "echo 'error: unrecognized subcommand' >&2; exit 2",
            "exit 127",
        ] {
            let dir = match TempDir::new() {
                Ok(dir) => dir,
                Err(error) => panic!("tempdir failed: {error}"),
            };
            write_script(dir.path(), "fake", body);
            let spec = spec("fake", r#"["--version"]"#, r#"["auth", "status"]"#);
            let found = detect_with(&spec, &path_of(dir.path()), &[], None, patient());
            assert!(
                matches!(found.signin, SignIn::Unknown(_)),
                "{body}: {:?}",
                found.signin
            );
        }
    }

    #[test]
    fn a_probe_that_hangs_is_unknown() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        write_script(dir.path(), "fake", "sleep 30");
        let spec = spec("fake", r#"["--version"]"#, r#"["auth", "status"]"#);
        let binary = dir.path().join("fake");
        let signin = detect_signin(&spec, &binary, &[], None, Duration::from_millis(250));
        match &signin {
            SignIn::Unknown(reason) => {
                assert!(reason.contains("did not finish"), "reason: {reason}");
            }
            other => panic!("expected unknown, got {other:?}"),
        }
        // A timeout is one a cache must not keep, and it does not remove the
        // program from the backups (A30).
        assert!(signin.timed_out());
        assert!(signin.eligible());
    }

    #[test]
    fn a_probe_killed_by_a_signal_is_unknown_not_signed_out() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        write_script(dir.path(), "fake", "kill -9 $$");
        let spec = spec("fake", r#"["--version"]"#, r#"["auth", "status"]"#);
        let binary = dir.path().join("fake");
        let signin = detect_signin(&spec, &binary, &[], None, Duration::from_secs(10));
        assert!(
            matches!(&signin, SignIn::Unknown(reason) if reason.contains("signal")),
            "{signin:?}"
        );
        assert!(signin.eligible() && !signin.timed_out());
    }

    #[test]
    fn pis_json_and_a_provider_list_are_read_not_their_exit_code() {
        assert_eq!(
            pi_signin("{\"status\":\"ready\",\"provider\":\"anthropic\",\"authType\":\"oauth\"}\n"),
            SignIn::SignedIn
        );
        assert_eq!(
            pi_signin(
                "{\"status\":\"not_ready\",\"provider\":\"x\",\"reason\":\"credentials_not_configured\"}"
            ),
            SignIn::SignedOut
        );
        assert!(matches!(
            pi_signin("{\"status\":\"invalid\",\"reason\":\"invalid_state\"}"),
            SignIn::Unknown(_)
        ));
        assert!(matches!(pi_signin("Error: boom"), SignIn::Unknown(_)));
        // `opencode auth list` on a home with no credentials exits 0 (A53).
        let empty = "\u{1b}[0m\n\u{250c}  Credentials ~/.local/share/opencode/auth.json\n\u{2502}\n\u{2514}  0 credentials\n";
        assert_eq!(provider_list_signin(empty), SignIn::SignedOut);
        let env_only = format!(
            "{empty}\n\u{250c}  Environment\n\u{2502}\n\u{25cf}  Anthropic ANTHROPIC_API_KEY\n\u{2514}  1 environment variable\n"
        );
        assert_eq!(provider_list_signin(&env_only), SignIn::SignedIn);
        assert_eq!(
            provider_list_signin("\u{2514}  2 credentials\n"),
            SignIn::SignedIn
        );
        assert!(matches!(
            provider_list_signin("usage: opencode"),
            SignIn::Unknown(_)
        ));
        assert!(!SignIn::Unknown(NOT_INSTALLED.to_owned()).eligible());
        assert!(!SignIn::SignedOut.eligible());
    }

    #[test]
    fn the_shipped_probes_read_their_output() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/harness");
        let specs = match crate::spec::load_dir(&dir) {
            Ok(specs) => specs,
            Err(error) => panic!("the shipped harness table must load: {error}"),
        };
        let how = |id: &str| {
            specs
                .iter()
                .find(|spec| spec.id == id)
                .map(|spec| spec.detect.signin_output)
        };
        assert_eq!(how("pi"), Some(SigninOutput::PiJson));
        assert_eq!(how("opencode"), Some(SigninOutput::ProviderList));
        assert_eq!(how("kilo"), Some(SigninOutput::ProviderList));
        assert_eq!(how("claude"), Some(SigninOutput::ExitCode));
        assert_eq!(how("antigravity"), Some(SigninOutput::ExitCode));
    }

    #[test]
    fn a_missing_binary_is_not_installed() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        let spec = spec("fake", r#"["--version"]"#, r#"["auth", "status"]"#);
        let found = detect_with(&spec, &path_of(dir.path()), &[], None, patient());
        assert_eq!(found.binary, None);
        assert_eq!(found.version, None);
        assert_eq!(found.signin, SignIn::Unknown("not installed".to_owned()));
    }

    #[test]
    fn a_model_probe_without_a_model_is_unknown() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        write_script(dir.path(), "fake", "exit 0");
        let signin = r#"["auth", "check", "--model", "{model}"]"#;
        let spec = spec("fake", r#"["--version"]"#, signin);
        let found = detect_with(&spec, &path_of(dir.path()), &[], None, patient());
        assert_eq!(found.signin, SignIn::Unknown("needs a model".to_owned()));

        let found = detect_with(&spec, &path_of(dir.path()), &[], Some("m/one"), patient());
        assert_eq!(found.signin, SignIn::SignedIn);
    }

    #[test]
    fn a_spec_without_a_probe_is_unknown() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        write_script(dir.path(), "fake", "exit 0");
        let mut spec = spec("fake", r#"["--version"]"#, r#"["auth"]"#);
        spec.detect.signin_args = None;
        let found = detect_with(&spec, &path_of(dir.path()), &[], None, patient());
        assert_eq!(found.signin, SignIn::Unknown("no probe".to_owned()));
    }

    #[test]
    fn scrapes_a_version_out_of_noisy_output() {
        assert_eq!(
            first_version("claude 2.1.311 (Claude Code)"),
            Some("2.1.311".to_owned())
        );
        assert_eq!(first_version("codex-cli/0.9"), Some("0.9".to_owned()));
        assert_eq!(first_version("v1.2.3"), Some("1.2.3".to_owned()));
        assert_eq!(first_version("1.2.3.4"), None);
        assert_eq!(first_version("no version here"), None);
    }

    #[test]
    fn runs_a_command_with_an_adjusted_environment() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        write_script(dir.path(), "fake", "echo \"$FAKE_KEPT-$FAKE_DROPPED\"");
        let env = vec![
            ("FAKE_KEPT".to_owned(), Some("kept".to_owned())),
            ("FAKE_DROPPED".to_owned(), None),
        ];
        let binary = dir.path().join("fake");
        let output = run_with_timeout(&binary, &[], &env, Duration::from_secs(5));
        match output {
            Ok(output) => {
                let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                assert_eq!(text, "kept-");
                assert!(output.status.success());
            }
            Err(error) => panic!("running the fake failed: {error}"),
        }
    }

    #[test]
    fn detects_every_spec_in_parallel() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        write_script(
            dir.path(),
            "one",
            "case \"$1\" in\n  --version) echo 'one 1.0' ;;\nesac",
        );
        write_script(
            dir.path(),
            "two",
            "case \"$1\" in\n  --version) echo 'two 2.0' ;;\nesac",
        );
        let specs = vec![
            spec("one", r#"["--version"]"#, r#"["auth"]"#),
            spec("two", r#"["--version"]"#, r#"["auth"]"#),
        ];
        let found = detect_all_with(
            &specs,
            &path_of(dir.path()),
            &[],
            &BTreeMap::new(),
            patient(),
        );
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].version.as_deref(), Some("1.0"));
        assert_eq!(found[1].version.as_deref(), Some("2.0"));
        assert_eq!(found[0].signin, SignIn::SignedIn);
    }

    /// Whether `pid` is still a live process.
    fn alive(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    /// How long a fake probe is given to fork its background child and record
    /// that child's pid. It cannot be short: the kill that ends the probe also
    /// ends any chance of the pid file appearing, and on a cold and loaded
    /// machine a first `sh` start has been seen to take seconds.
    const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

    /// The body of a fake probe that forks a background child, records that
    /// child's pid before doing anything else, then blocks until the probe's
    /// timeout kills it. Writing the pid first means the record exists even if
    /// the kill lands in the middle of the script.
    fn forker_body(pidfile: &Path) -> String {
        format!("sleep 30 & echo $! > {}\nsleep 30", pidfile.display())
    }

    /// The pid [`forker_body`]'s script wrote, waiting up to 5 s for the file to
    /// appear and hold a pid: the write and the kill can land close together, so
    /// nothing here races the timeout on a fixed delay.
    fn script_child_pid(pidfile: &Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(pid) = fs::read_to_string(pidfile) {
                let pid = pid.trim().to_owned();
                if !pid.is_empty() {
                    return pid;
                }
            }
            assert!(
                Instant::now() < deadline,
                "waiting for {} to hold a pid",
                pidfile.display()
            );
            thread::sleep(POLL_INTERVAL);
        }
    }

    /// Waits up to 5 s for a timed-out probe's background child to disappear,
    /// then asserts that it did.
    fn assert_grandchild_dead(pid: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(pid) && Instant::now() < deadline {
            thread::sleep(POLL_INTERVAL);
        }
        assert!(
            !alive(pid),
            "the background child {pid} survived the timeout"
        );
    }

    #[test]
    fn a_timeout_kills_what_the_probe_started() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        let pidfile = dir.path().join("child.pid");
        write_script(dir.path(), "forker", &forker_body(&pidfile));
        let binary = dir.path().join("forker");

        // Long enough that the script records its child's pid before the
        // timeout fires, even on a cold and loaded machine.
        let out = run_with_timeout(&binary, &[], &[], PROBE_TIMEOUT);
        assert!(
            matches!(out, Err(DetectError::Timeout { .. })),
            "expected a timeout, got {out:?}"
        );
        let pid = script_child_pid(&pidfile);
        assert_grandchild_dead(&pid);
    }

    /// NA29: a probe that exits cleanly while a background child holds its
    /// pipe keeps what it printed, and the child is killed with the group.
    #[test]
    fn a_clean_exit_with_a_pipe_held_open_keeps_the_output_and_kills_the_holder() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        let pidfile = dir.path().join("holder.pid");
        write_script(
            dir.path(),
            "holder",
            &format!(
                "echo hello\nsleep 30 & echo $! > {}\nexit 0",
                pidfile.display()
            ),
        );
        let out = match run_with_timeout(&dir.path().join("holder"), &[], &[], PROBE_TIMEOUT) {
            Ok(out) => out,
            Err(error) => panic!("expected output, got {error}"),
        };
        assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");
        let pid = script_child_pid(&pidfile);
        assert_grandchild_dead(&pid);
    }

    /// Carries the fixture directory from
    /// [`a_timeout_ignores_a_kill_on_the_path`] to the ignored test it runs in
    /// a child process.
    const POISON_ENV: &str = "SHRPD_KILL_PATH_FIXTURE";

    /// The child half of [`a_timeout_ignores_a_kill_on_the_path`]: a probe that
    /// forks a background child times out under a `PATH` whose first entry
    /// holds a fake `kill`. Only meaningful in a process started with that
    /// `PATH`, so the test above is the one that runs it.
    #[test]
    #[ignore = "run by a_timeout_ignores_a_kill_on_the_path"]
    fn times_out_under_a_poisoned_path() {
        let dir = match std::env::var(POISON_ENV) {
            Ok(dir) => PathBuf::from(dir),
            Err(error) => panic!("{POISON_ENV} is not set: {error}"),
        };
        let pidfile = dir.join("child.pid");
        write_script(&dir, "forker", &forker_body(&pidfile));

        // Long enough for the script to record its child's pid under load; the
        // parent test polls for that file and for the grandchild's death.
        let out = run_with_timeout(&dir.join("forker"), &[], &[], PROBE_TIMEOUT);
        assert!(
            matches!(out, Err(DetectError::Timeout { .. })),
            "expected a timeout, got {out:?}"
        );
    }

    #[test]
    fn a_timeout_ignores_a_kill_on_the_path() {
        let dir = match TempDir::new() {
            Ok(dir) => dir,
            Err(error) => panic!("tempdir failed: {error}"),
        };
        let fixture = dir.path();
        let marker = fixture.join("marker");
        write_script(fixture, "kill", &format!("echo ran > {}", marker.display()));
        let real_path = std::env::var("PATH").unwrap_or_default();
        let poisoned = format!("{}:{real_path}", fixture.display());
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(error) => panic!("current_exe failed: {error}"),
        };
        let child = Command::new(exe)
            // A substring filter, not `--exact`: the child names no module
            // path, so it survives the test moving inside `mod tests`.
            .args([
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "times_out_under_a_poisoned_path",
            ])
            .env("PATH", &poisoned)
            .env(POISON_ENV, fixture)
            .stdout(Stdio::null())
            .status();
        match child {
            Ok(status) => assert!(status.success(), "the child test failed: {status:?}"),
            Err(error) => panic!("running the child test failed: {error}"),
        }
        assert!(
            !marker.exists(),
            "a kill earlier on PATH ran during cleanup"
        );
        let pid = script_child_pid(&fixture.join("child.pid"));
        assert_grandchild_dead(&pid);
    }
}
