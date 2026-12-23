//! Running a repository's gate commands in a worktree.
//!
//! The commands are strings the repository's own config defines, so each one
//! runs through `/bin/sh -c` in the worktree: they are shell by nature (`&&`,
//! pipes). Everything else is the care a probe gets too — a step leads its own
//! process group, so a timeout can take down the children it started, and only
//! the tail of the output is kept, because a failing build prints megabytes and
//! the tail is what the event can carry.

use std::fs::{File, OpenOptions, remove_file};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use shprd_core::baseline::{BaselineEntry, fingerprint, relativize};
use shprd_core::event::{GATE_DIGEST_CHARS, GATE_OUTPUT_TAIL_CHARS, GateStep};
use shprd_core::spawn;

use crate::git::Git;

/// The shell every gate command runs in.
const SHELL: &str = "/bin/sh";

/// How often a running step is asked whether it has exited.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How many lines of a step's output are kept.
const TAIL_LINES: usize = 40;

/// How many bytes of a step's capture file are read back: enough for a whole
/// workspace test run, so a failure printed early is still found.
const TAIL_BYTES: u64 = 8 * 1024 * 1024;

/// How many lines of one `---- test stdout ----` block a digest keeps.
const BLOCK_LINES: usize = 40;

/// What a failed gate step's output starts with when a time limit stopped it,
/// so a caller can tell a timeout from a failing test.
pub const TIMED_OUT_PREFIX: &str = "Stopped: ";

/// Why a step ended the way it did, when it did not simply pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// It ran past the time limit and was killed.
    TimedOut(Duration),
    /// A signal ended it (unix), or its status could not be read.
    Signal(i32),
    /// It exited with a non-zero code.
    Exit(i32),
    /// Its status could not be read.
    Unknown,
}

/// The plain words for a signal number.
fn signal_words(signal: i32) -> String {
    let name = match signal {
        1 => "hangup (SIGHUP)",
        2 => "interrupt (SIGINT)",
        6 => "abort (SIGABRT)",
        9 => {
            "kill (SIGKILL), which the system does when it runs out of memory or a person stops it"
        }
        11 => "crash (SIGSEGV)",
        15 => "terminate (SIGTERM)",
        24 => "CPU time limit (SIGXCPU)",
        _ => return format!("signal {signal}"),
    };
    format!("signal {signal}, {name}")
}

/// One sentence saying why a step stopped, for the head of its output.
fn stop_words(stop: Stop) -> String {
    match stop {
        Stop::TimedOut(limit) => {
            let secs = limit.as_secs();
            let span = if secs >= 120 && secs % 60 == 0 {
                format!("{} minutes", secs / 60)
            } else {
                format!("{secs} seconds")
            };
            format!(
                "{TIMED_OUT_PREFIX}it ran past the time limit of {span} and was killed, so the output below is cut where it was."
            )
        }
        Stop::Signal(signal) => format!(
            "Stopped: it was ended by {}, so the output below is cut where it was.",
            signal_words(signal)
        ),
        Stop::Exit(code) => format!("It exited with status {code}."),
        Stop::Unknown => String::from("Stopped: its exit status could not be read."),
    }
}

/// Whether output says a disk filled up.
pub fn out_of_space(output: &str) -> bool {
    let lower = output.to_lowercase();
    lower.contains("no space left on device") || lower.contains("os error 28")
}

/// A failed step's output as a finding keeps it: one line on why it stopped,
/// every failing test's block, every `panicked at`, `error[...]` and
/// `failures:` list, and the last lines, in the order they were printed.
///
/// The head of a run is where a failure usually sits and the tail is where a
/// killed run stopped; a plain tail keeps only the second.
fn digest(text: &str, stop: Option<Stop>) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut header = stop.map(stop_words).unwrap_or_default();
    if out_of_space(text) {
        if !header.is_empty() {
            header.push('\n');
        }
        header.push_str("The disk ran out of space (No space left on device).");
    }
    let tail_from = lines.len().saturating_sub(TAIL_LINES);
    let mut keep = vec![false; lines.len()];
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim_start();
        if trimmed.starts_with("---- ") && trimmed.trim_end().ends_with(" ----") {
            let mut end = index + 1;
            while end < lines.len()
                && end - index < BLOCK_LINES
                && !lines[end].starts_with("---- ")
                && lines[end] != "failures:"
                && !lines[end].starts_with("test result:")
            {
                end += 1;
            }
            for flag in &mut keep[index..end] {
                *flag = true;
            }
            index = end;
            continue;
        }
        if trimmed == "failures:" {
            let mut end = index + 1;
            while end < lines.len() && !lines[end].trim().is_empty() {
                end += 1;
            }
            for flag in &mut keep[index..end] {
                *flag = true;
            }
            index = end;
            continue;
        }
        if line.contains("panicked at")
            || trimmed.starts_with("error[")
            || trimmed.starts_with("error:")
            || trimmed.starts_with("test result: FAILED")
            || trimmed.ends_with("FAILED")
        {
            keep[index] = true;
        }
        index += 1;
    }
    let mut important = String::new();
    let mut gap = false;
    for (at, line) in lines[..tail_from].iter().enumerate() {
        if keep[at] {
            if gap {
                important.push_str("...\n");
                gap = false;
            }
            important.push_str(line);
            important.push('\n');
        } else if !important.is_empty() {
            gap = true;
        }
    }
    let mut tail = lines[tail_from..].join("\n");
    let tail_chars = tail.chars().count();
    if tail_chars > GATE_OUTPUT_TAIL_CHARS {
        tail = tail
            .chars()
            .skip(tail_chars - GATE_OUTPUT_TAIL_CHARS)
            .collect();
    }
    let mut out = header;
    if !important.is_empty() {
        let used = out.chars().count() + tail.chars().count() + 8;
        let budget = GATE_DIGEST_CHARS.saturating_sub(used);
        if important.chars().count() > budget {
            important = important.chars().take(budget).collect::<String>() + "\n(cut)\n";
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&important);
        if gap || tail_from > 0 {
            out.push_str("...\n");
        }
    } else if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(&tail);
    out
}

/// The package name a `Cargo.toml` declares in its `[package]` table, when it
/// has one (a workspace-only manifest has none).
fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package
            && let Some(rest) = line.strip_prefix("name")
            && let Some(value) = rest.trim_start().strip_prefix('=')
        {
            let name = value.trim().trim_matches('"');
            return (!name.is_empty()).then(|| name.to_string());
        }
    }
    None
}

/// The crate (package name) a repo-relative `path` belongs to: the nearest
/// `Cargo.toml` above it with a `[package]` inside `worktree`.
fn crate_of(worktree: &Path, path: &str) -> Option<String> {
    let mut dir = Path::new(path).parent();
    while let Some(current) = dir {
        let manifest = worktree.join(current).join("Cargo.toml");
        if let Some(name) = std::fs::read_to_string(&manifest)
            .ok()
            .and_then(|text| package_name(&text))
        {
            return Some(name);
        }
        dir = current.parent();
    }
    None
}

/// Whether the diff of `path` between `base_ref` and `HEAD` adds or removes a
/// line that declares a public item (`pub fn`, `pub struct`, ...): a change a
/// dependent crate can feel. `pub(crate)` and the like are not public API.
/// When git cannot tell, the answer is yes, so dependents are tested rather
/// than skipped.
fn public_api_changed(worktree: &Path, base_ref: &str, path: &str) -> bool {
    if !path.ends_with(".rs") {
        return false;
    }
    let range = format!("{base_ref}...HEAD");
    match Git::new(worktree).run(&["diff", "-U0", &range, "--", path]) {
        Ok(diff) => diff.lines().any(|line| {
            (line.starts_with('+') || line.starts_with('-'))
                && !line.starts_with("+++")
                && !line.starts_with("---")
                && line[1..].trim_start().starts_with("pub ")
        }),
        Err(_) => true,
    }
}

/// Every `Cargo.toml` under `dir`, skipping build output and hidden folders.
fn manifests(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !(name.starts_with('.') || name == "target" || name == "node_modules") {
                manifests(&path, out, depth + 1);
            }
        } else if name == "Cargo.toml" {
            out.push(path);
        }
    }
}

/// The dependency names a manifest lists in any `dependencies` table.
fn dependency_names(manifest: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_deps = false;
    for line in manifest.lines() {
        let line = line.trim();
        if let Some(header) = line.strip_prefix('[') {
            let header = header.trim_end_matches(']');
            in_deps = header.ends_with("dependencies");
            if let Some((_, dep)) = header.split_once("dependencies.") {
                names.push(dep.trim().to_string());
            }
        } else if in_deps && let Some((key, _)) = line.split_once('=') {
            let key = key.trim();
            let key = key
                .split('.')
                .next()
                .unwrap_or(key)
                .trim()
                .trim_matches('"');
            if !key.is_empty() && !key.starts_with('#') {
                names.push(key.to_string());
            }
        }
    }
    names
}

/// The `cargo test -p <crate>` commands for the crates `paths` (repo-relative
/// changed files) belong to, found by walking each path up to its nearest
/// `Cargo.toml` with a `[package]` inside `worktree`. When a changed crate's
/// public API changed (a `pub` line in its Rust sources differs from
/// `base_ref`), the workspace crates that depend on it, directly or not, are
/// tested too. Sorted and without repeats; empty for a repository with no Cargo
/// packages.
pub fn changed_crate_tests(worktree: &Path, base_ref: &str, paths: &[String]) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    let mut api_changed = std::collections::BTreeSet::new();
    for path in paths {
        if let Some(name) = crate_of(worktree, path) {
            if !api_changed.contains(&name) && public_api_changed(worktree, base_ref, path) {
                api_changed.insert(name.clone());
            }
            names.insert(name);
        }
    }
    if !api_changed.is_empty() {
        let mut files = Vec::new();
        manifests(worktree, &mut files, 0);
        let crates: Vec<(String, Vec<String>)> = files
            .iter()
            .filter_map(|file| std::fs::read_to_string(file).ok())
            .filter_map(|text| package_name(&text).map(|name| (name, dependency_names(&text))))
            .collect();
        let mut frontier = api_changed;
        while !frontier.is_empty() {
            let mut next = std::collections::BTreeSet::new();
            for (name, deps) in &crates {
                if !names.contains(name) && deps.iter().any(|dep| frontier.contains(dep)) {
                    names.insert(name.clone());
                    next.insert(name.clone());
                }
            }
            frontier = next;
        }
    }
    names
        .into_iter()
        .map(|name| format!("cargo test -p {name}"))
        .collect()
}

/// What running a gate's commands produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateRun {
    /// True when every command that ran passed.
    pub passed: bool,
    /// The commands that ran, in order, stopping at the first failure.
    pub steps: Vec<GateStep>,
}

/// Runs `commands` in `worktree`, in order, stopping at the first failure.
///
/// Each command is run with `/bin/sh -c` and `timeout_per_step` to finish. A
/// step that takes longer is killed, with the whole process group it leads, and
/// counts as a failure: its `exit_code` is `None`. `env` starts from this
/// process's environment without its `HERDR_*`, `HC_*` and `SHPRD_*`
/// variables (the service's own Herdr, core and session), where a [`Some`] entry sets a
/// variable and a [`None`] entry removes one.
pub fn run_gate(
    worktree: &Path,
    commands: &[String],
    timeout_per_step: Duration,
    env: &[(String, Option<String>)],
) -> GateRun {
    let mut steps = Vec::new();
    let mut passed = true;
    for command in commands {
        let step = run_step(worktree, command, timeout_per_step, env);
        let ok = step.exit_code == Some(0);
        steps.push(step);
        if !ok {
            passed = false;
            break;
        }
    }
    GateRun { passed, steps }
}

/// Runs each of `commands` on its own in `worktree` (the base) and records how
/// each fared, passing or failing, with a fingerprint of the failure.
///
/// Unlike [`run_gate`] a failure does not stop the rest: a baseline needs every
/// gate's state.
pub fn run_baseline(
    worktree: &Path,
    commands: &[String],
    base_sha: &str,
    timeout_per_step: Duration,
    env: &[(String, Option<String>)],
) -> Vec<BaselineEntry> {
    commands
        .iter()
        .map(|command| {
            let step = run_step(worktree, command, timeout_per_step, env);
            let passed = step.exit_code == Some(0);
            BaselineEntry {
                command: command.clone(),
                passed,
                exit_code: step.exit_code,
                fingerprint: if passed {
                    Default::default()
                } else {
                    fingerprint(&relativize(&step.output_tail, worktree))
                },
                base_sha: base_sha.to_string(),
            }
        })
        .collect()
}

/// Runs one command, and captures the tail of what it printed.
fn run_step(
    worktree: &Path,
    command: &str,
    timeout: Duration,
    env: &[(String, Option<String>)],
) -> GateStep {
    let started = Instant::now();
    let capture = Capture::new();
    let mut shell = Command::new(SHELL);
    shell
        .arg("-c")
        .arg(command)
        .current_dir(worktree)
        .stdin(Stdio::null());
    match capture.streams() {
        Some((out, err)) => {
            shell.stdout(Stdio::from(out)).stderr(Stdio::from(err));
        }
        None => {
            shell.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    // The service runs inside the person's Herdr, so its environment names the
    // real desktop's socket and core, and carries its own `SHPRD_*` session
    // variables. A gate must not see them: a test that reads
    // `HERDR_SOCKET_PATH` would talk to the live desktop, and one that reads
    // `SHPRD_HOME` or `SHPRD_REPO` would use the service's data, as a worker's
    // own clean run does not.
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(|name| {
            name.starts_with("HERDR_") || name.starts_with("HC_") || name.starts_with("SHPRD_")
        }) {
            shell.env_remove(&key);
        }
    }
    for (key, value) in env {
        match value {
            Some(value) => shell.env(key, value),
            None => shell.env_remove(key),
        };
    }
    // The step leads its own process group, so a timeout can take down the
    // children it started as well as the shell that started them.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        shell.process_group(0);
    }

    let mut child = match spawn::child(&mut shell) {
        Ok(child) => child,
        Err(source) => {
            return GateStep {
                command: command.to_string(),
                exit_code: None,
                duration_ms: 0,
                output_tail: format!("could not start {SHELL}: {source}"),
            };
        }
    };
    let deadline = started + timeout;
    let (exit_code, stop) = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                break match (status.code(), signal_of(&status)) {
                    (Some(0), _) => (Some(0), None),
                    (Some(code), _) => (Some(code), Some(Stop::Exit(code))),
                    (None, Some(signal)) => (None, Some(Stop::Signal(signal))),
                    (None, None) => (None, Some(Stop::Unknown)),
                };
            }
            Ok(None) => {}
            Err(_) => {
                kill(&mut child);
                break (None, Some(Stop::Unknown));
            }
        }
        if Instant::now() >= deadline {
            kill(&mut child);
            break (None, Some(Stop::TimedOut(timeout)));
        }
        thread::sleep(POLL_INTERVAL);
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let output_tail = capture.tail(stop);
    GateStep {
        command: command.to_string(),
        exit_code,
        duration_ms,
        output_tail,
    }
}

/// The file a step's combined stdout and stderr is written to.
///
/// A file rather than a pipe: nothing has to drain it while the step runs, so a
/// step that prints far more than a pipe buffer holds cannot deadlock the gate.
/// The name carries the process id and a counter, so concurrent gates in one
/// process never share one.
#[derive(Debug)]
struct Capture {
    /// Where the output goes, when a file could be made.
    path: Option<PathBuf>,
    /// The open file both streams are duplicated from.
    file: Option<File>,
}

impl Capture {
    /// Creates the capture file for one step.
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "shprd-gate-{}-{}.log",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        match OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&path)
        {
            Ok(file) => Self {
                path: Some(path),
                file: Some(file),
            },
            Err(_) => Self {
                path: None,
                file: None,
            },
        }
    }

    /// Two write handles for the child's stdout and stderr, or `None`.
    ///
    /// A duplication that fails drops both streams rather than half the output:
    /// no gate verdict depends on the tail, so losing it is safe.
    fn streams(&self) -> Option<(File, File)> {
        let file = self.file.as_ref()?;
        let out = file.try_clone().ok()?;
        let err = file.try_clone().ok()?;
        Some((out, err))
    }

    /// The last [`TAIL_LINES`] lines, capped at [`GATE_OUTPUT_TAIL_CHARS`].
    ///
    /// The file is read, never waited on, so a grandchild that inherited the
    /// descriptor and stays alive cannot hold the gate open.
    fn tail(&self, stop: Option<Stop>) -> String {
        let Some(path) = &self.path else {
            return stop.map(stop_words).unwrap_or_default();
        };
        let text = read_back(path);
        let _ = remove_file(path);
        match stop {
            // A passing step keeps the plain tail; only a failure is digested.
            None => tail_lines(&text),
            Some(_) => digest(&text, stop),
        }
    }
}

/// Reads the last bytes of `path` back as text, without following a file that grew.
fn read_back(path: &Path) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    if len > TAIL_BYTES && file.seek(SeekFrom::Start(len - TAIL_BYTES)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).to_string()
}

/// The signal that ended a process, when one did.
#[cfg(unix)]
fn signal_of(status: &std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt as _;
    status.signal()
}

/// The signal that ended a process: none off unix.
#[cfg(not(unix))]
fn signal_of(_status: &std::process::ExitStatus) -> Option<i32> {
    None
}

/// The last [`TAIL_LINES`] lines of `text`, capped at [`GATE_OUTPUT_TAIL_CHARS`].
fn tail_lines(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(TAIL_LINES);
    let joined = lines[start..].join("\n");
    let count = joined.chars().count();
    if count > GATE_OUTPUT_TAIL_CHARS {
        return joined
            .chars()
            .skip(count - GATE_OUTPUT_TAIL_CHARS)
            .collect();
    }
    joined
}

/// Kills a step that timed out or failed, and every process it started, then
/// reaps it.
fn kill(child: &mut Child) {
    // A group kill that fails is not fatal: the direct child kill and the reap
    // below always run, so at worst the step's grandchildren outlive it.
    #[cfg(unix)]
    let _group_signalled = kill_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// The absolute path of the system `kill`, when one of its standard locations
/// exists. It is never resolved through `PATH`.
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
/// Linux parses a leading `-` as an option and never sees the negative
/// process-group id. Returns whether `kill` ran and reported success.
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
    spawn::status(&mut command).is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The commands a test runs, as config strings.
    fn commands(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| item.to_string()).collect()
    }

    /// A directory that stands in for a worktree.
    fn worktree() -> tempfile::TempDir {
        match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("temp dir failed: {err}"),
        }
    }

    #[test]
    fn changed_files_name_the_crates_to_test() {
        let dir = worktree();
        let root = dir.path();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            if let Some(parent) = full.parent()
                && let Err(err) = std::fs::create_dir_all(parent)
            {
                panic!("mkdir failed: {err}");
            }
            if let Err(err) = std::fs::write(full, text) {
                panic!("write failed: {err}");
            }
        };
        write("Cargo.toml", "[workspace]\nmembers = [\"crates/a\"]\n");
        write("crates/a/Cargo.toml", "[package]\nname = \"alpha\"\n");
        write("crates/b/Cargo.toml", "[package]\nname=\"beta\"\n");
        let paths = commands(&[
            "crates/a/src/lib.rs",
            "crates/a/tests/x.rs",
            "crates/b/src/m.rs",
            "README.md",
        ]);
        assert_eq!(
            changed_crate_tests(root, "main", &paths),
            commands(&["cargo test -p alpha", "cargo test -p beta"])
        );
        assert!(changed_crate_tests(root, "main", &commands(&["README.md"])).is_empty());
    }

    #[test]
    fn a_public_api_change_also_tests_the_dependent_crates() {
        let dir = worktree();
        let root = dir.path();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            if let Some(parent) = full.parent()
                && let Err(err) = std::fs::create_dir_all(parent)
            {
                panic!("mkdir failed: {err}");
            }
            if let Err(err) = std::fs::write(full, text) {
                panic!("write failed: {err}");
            }
        };
        let git = |args: &[&str]| {
            if let Err(err) = Git::new(root).run(args) {
                panic!("git {args:?} failed: {err}");
            }
        };
        write("lib/Cargo.toml", "[package]\nname = \"base_lib\"\n");
        write("lib/src/lib.rs", "fn private() {}\n");
        write(
            "app/Cargo.toml",
            "[package]\nname = \"app\"\n\n[dependencies]\nbase_lib = { path = \"../lib\" }\n",
        );
        write("other/Cargo.toml", "[package]\nname = \"other\"\n");
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=shprd test",
            "-c",
            "user.email=t@e.st",
            "commit",
            "-qm",
            "base",
        ]);
        git(&["checkout", "-q", "-b", "task"]);
        write("lib/src/lib.rs", "fn private() { let _ = 1; }\n");
        git(&[
            "-c",
            "user.name=shprd test",
            "-c",
            "user.email=t@e.st",
            "commit",
            "-qam",
            "private",
        ]);
        let paths = commands(&["lib/src/lib.rs"]);
        assert_eq!(
            changed_crate_tests(root, "main", &paths),
            commands(&["cargo test -p base_lib"])
        );
        write("lib/src/lib.rs", "pub fn api() {}\n");
        git(&[
            "-c",
            "user.name=shprd test",
            "-c",
            "user.email=t@e.st",
            "commit",
            "-qam",
            "public",
        ]);
        assert_eq!(
            changed_crate_tests(root, "main", &paths),
            commands(&["cargo test -p app", "cargo test -p base_lib"])
        );
    }

    #[test]
    fn every_passing_command_runs_in_order() {
        let dir = worktree();
        let run = run_gate(
            dir.path(),
            &commands(&["true", "echo hi"]),
            Duration::from_secs(10),
            &[],
        );
        assert!(run.passed, "{run:?}");
        assert_eq!(run.steps.len(), 2);
        assert_eq!(run.steps[0].command, "true");
        assert_eq!(run.steps[0].exit_code, Some(0));
        assert_eq!(run.steps[1].exit_code, Some(0));
        assert!(
            run.steps[1].output_tail.contains("hi"),
            "the tail keeps what the step printed: {run:?}"
        );
    }

    #[test]
    fn the_first_failure_stops_the_gate() {
        let dir = worktree();
        let run = run_gate(
            dir.path(),
            &commands(&["true", "false", "echo unreachable"]),
            Duration::from_secs(10),
            &[],
        );
        assert!(!run.passed);
        assert_eq!(run.steps.len(), 2, "the step after the failure never runs");
        assert_eq!(run.steps[1].exit_code, Some(1));
    }

    #[test]
    fn a_step_that_outruns_its_timeout_is_killed_and_fails() {
        let dir = worktree();
        let run = run_gate(
            dir.path(),
            &commands(&["sleep 5"]),
            Duration::from_millis(300),
            &[],
        );
        assert!(!run.passed);
        assert_eq!(run.steps.len(), 1);
        assert_eq!(
            run.steps[0].exit_code, None,
            "a killed step has no exit code"
        );
        assert!(
            run.steps[0].duration_ms < 3_000,
            "the gate must not wait for the sleep: {run:?}"
        );
    }

    #[test]
    fn commands_run_in_the_worktree_with_the_given_env() {
        let dir = worktree();
        if let Err(err) = std::fs::write(dir.path().join("marker"), "x") {
            panic!("write failed: {err}");
        }
        let env = vec![
            ("SHPRD_GATE_TEST".to_string(), Some("yes".to_string())),
            ("SHPRD_GATE_GONE".to_string(), None),
        ];
        let run = run_gate(
            dir.path(),
            &commands(&[
                "test -f marker",
                "test \"$SHPRD_GATE_TEST\" = yes",
                "test -z \"$SHPRD_GATE_GONE\"",
            ]),
            Duration::from_secs(10),
            &env,
        );
        assert!(run.passed, "{run:?}");
    }

    #[test]
    fn a_gate_does_not_see_the_services_herdr_hc_or_shprd_variables() {
        if std::env::var_os("SHPRD_GATE_CHILD").is_some() {
            let dir = worktree();
            let run = run_gate(
                dir.path(),
                &commands(&[
                    "test -z \"$HERDR_SOCKET_PATH\" && test -z \"$HC_SESSION\" && test -z \"$SHPRD_HOME\" && test -z \"$SHPRD_REPO\" && test -z \"$SHPRD_TASK\" && test \"$KEEP_ME\" = yes",
                ]),
                Duration::from_secs(10),
                &[],
            );
            assert!(run.passed, "{run:?}");
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            panic!("no test binary");
        };
        let status = Command::new(exe)
            .args([
                "--exact",
                "gate::tests::a_gate_does_not_see_the_services_herdr_hc_or_shprd_variables",
            ])
            .env("SHPRD_GATE_CHILD", "1")
            .env("HERDR_SOCKET_PATH", "/nonexistent/desktop.sock")
            .env("HC_SESSION", "desktop")
            .env("SHPRD_HOME", "/nonexistent/home")
            .env("SHPRD_REPO", "/nonexistent/repo")
            .env("SHPRD_TASK", "T1")
            .env("KEEP_ME", "yes")
            .status();
        assert!(status.is_ok_and(|status| status.success()));
    }

    #[test]
    fn a_baseline_records_every_gate_with_its_failure() {
        let dir = worktree();
        let entries = run_baseline(
            dir.path(),
            &commands(&["echo '5 errors'; exit 1", "true"]),
            "abc",
            Duration::from_secs(10),
            &[],
        );
        assert_eq!(entries.len(), 2, "a failure does not stop the rest");
        assert!(!entries[0].passed);
        assert_eq!(entries[0].fingerprint.errors, Some(5));
        assert!(entries[1].passed);
    }

    #[test]
    fn the_tail_keeps_the_last_forty_lines() {
        let mut text = String::new();
        for number in 1..=100 {
            text.push_str(&format!("line {number}\n"));
        }
        let tail = tail_lines(&text);
        assert_eq!(tail.lines().count(), TAIL_LINES);
        assert!(tail.starts_with("line 61"), "{tail}");
        assert!(tail.ends_with("line 100"), "{tail}");
    }

    #[test]
    fn the_tail_is_capped_in_characters() {
        let huge = "x".repeat(10_000);
        let tail = tail_lines(&huge);
        assert_eq!(tail.chars().count(), GATE_OUTPUT_TAIL_CHARS);
    }

    /// A failing run's output with its blocks early and a long quiet tail.
    fn failing_run_output() -> String {
        let mut text = String::from(
            "running 2 tests\ntest a_good ... ok\ntest a_bad ... FAILED\n\nfailures:\n\n",
        );
        text.push_str("---- a_bad stdout ----\nthread 'a_bad' panicked at src/lib.rs:9:5:\nassertion failed: left == right\n\nfailures:\n    a_bad\n\n");
        text.push_str("test result: FAILED. 1 passed; 1 failed\n");
        for n in 0..200 {
            text.push_str(&format!("   Compiling filler-{n}\n"));
        }
        text
    }

    #[test]
    fn a_failing_test_keeps_its_block_its_panic_and_the_exit_status() {
        let dir = worktree();
        if let Err(err) = std::fs::write(dir.path().join("out.txt"), failing_run_output()) {
            panic!("write failed: {err}");
        }
        let run = run_gate(
            dir.path(),
            &commands(&["cat out.txt; exit 101"]),
            Duration::from_secs(10),
            &[],
        );
        let step = &run.steps[0];
        assert_eq!(step.exit_code, Some(101));
        let tail = &step.output_tail;
        assert!(tail.starts_with("It exited with status 101."), "{tail}");
        assert!(tail.contains("---- a_bad stdout ----"), "{tail}");
        assert!(tail.contains("panicked at src/lib.rs:9:5"), "{tail}");
        assert!(tail.contains("    a_bad"), "{tail}");
        assert!(tail.contains("filler-199"), "the tail stays: {tail}");
        assert!(
            !tail.contains("filler-5\n"),
            "the quiet middle goes: {tail}"
        );
        assert!(tail.chars().count() <= GATE_DIGEST_CHARS);
    }

    #[test]
    fn a_killed_run_says_which_signal_ended_it() {
        let dir = worktree();
        let run = run_gate(
            dir.path(),
            &commands(&["echo half a run; kill -9 $$"]),
            Duration::from_secs(10),
            &[],
        );
        let step = &run.steps[0];
        assert_eq!(step.exit_code, None);
        assert!(
            step.output_tail.contains("signal 9"),
            "{}",
            step.output_tail
        );
        assert!(step.output_tail.contains("SIGKILL"), "{}", step.output_tail);
        assert!(
            step.output_tail.contains("half a run"),
            "{}",
            step.output_tail
        );
    }

    #[test]
    fn a_timed_out_run_names_the_limit_and_keeps_what_it_printed() {
        let dir = worktree();
        let run = run_gate(
            dir.path(),
            &commands(&["echo running 9 tests; sleep 5"]),
            Duration::from_secs(1),
            &[],
        );
        let step = &run.steps[0];
        assert_eq!(step.exit_code, None);
        assert!(
            step.output_tail.starts_with(TIMED_OUT_PREFIX),
            "{}",
            step.output_tail
        );
        assert!(
            step.output_tail.contains("time limit of 1 seconds"),
            "{}",
            step.output_tail
        );
        assert!(
            step.output_tail.contains("running 9 tests"),
            "{}",
            step.output_tail
        );
    }

    #[test]
    fn a_full_disk_is_said_in_plain_words() {
        let dir = worktree();
        let run = run_gate(
            dir.path(),
            &commands(&["echo 'write failed: No space left on device'; exit 1"]),
            Duration::from_secs(10),
            &[],
        );
        assert!(
            run.steps[0].output_tail.contains("disk ran out of space"),
            "{}",
            run.steps[0].output_tail
        );
    }

    #[test]
    fn a_passing_step_keeps_the_plain_tail() {
        let dir = worktree();
        let run = run_gate(
            dir.path(),
            &commands(&["echo fine"]),
            Duration::from_secs(10),
            &[],
        );
        assert_eq!(run.steps[0].output_tail, "fine");
    }
}
