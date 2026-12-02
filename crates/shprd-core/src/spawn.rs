//! Spawning an external program, retrying the `ETXTBSY` the kernel reports.
//!
//! `execve` fails with `ETXTBSY` ("Text file busy", os error 26) while any
//! process still holds a descriptor open for writing on the file being
//! executed, even a descriptor it merely inherited and never writes to. A
//! program that was written moments ago, and a child forked by another thread
//! in the same process between that fork and its own `execve`, are enough to
//! have a spawn refused for a few milliseconds. macOS never reports the error,
//! Linux does, and it shows up as a one-in-a-hundred failure in CI.
//!
//! The refusal is transient, so every spawn shprd makes goes through this
//! module: a spawn that fails with `ETXTBSY` is tried again after a short
//! backoff, up to [`BUSY_RETRY_DELAYS`] times. Any other error is returned at
//! once, and so is `ETXTBSY` once the retries are spent. This is the same
//! treatment Go's `os/exec` and cargo give the race.

use std::io::{self, Read};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// `ETXTBSY`, as the kernel reports it in [`io::Error::raw_os_error`].
///
/// It is 26 on both Linux and macOS; only Linux reports it for a busy
/// executable, which is why the race is invisible on a developer's machine.
#[cfg(unix)]
const ETXTBSY: i32 = 26;

/// How long to wait before each retry of a spawn the kernel refused with
/// `ETXTBSY`, one delay per retry after the first attempt.
///
/// The list has four entries, so a busy program is tried five times in all and
/// a spawn that stays busy costs about 150 ms before it fails.
pub const BUSY_RETRY_DELAYS: [Duration; 4] = [
    Duration::from_millis(10),
    Duration::from_millis(20),
    Duration::from_millis(40),
    Duration::from_millis(80),
];

/// Whether `error` is the kernel refusing to execute a file that is open for
/// writing.
fn is_busy(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::ExecutableFileBusy {
        return true;
    }
    #[cfg(unix)]
    {
        // Belt and braces: a std that did not map ETXTBSY to its own kind still
        // reports the raw number, which is the same on Linux and macOS.
        error.raw_os_error() == Some(ETXTBSY)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Runs `attempt` until it no longer fails with `ETXTBSY`.
///
/// The first attempt is immediate; each retry waits one more entry of
/// [`BUSY_RETRY_DELAYS`]. Any error other than `ETXTBSY` is returned at once,
/// and a spawn that is still busy after the last retry returns the last error,
/// so a caller can report it exactly as if no retry had happened.
///
/// The attempt is a closure rather than a [`Command`] so the policy can be
/// tested without a real race: a test hands in a spawn that fails with
/// `ETXTBSY` a fixed number of times and counts the calls.
pub fn retry_busy<T>(mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut delays = BUSY_RETRY_DELAYS.iter();
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(error) => {
                if !is_busy(&error) {
                    return Err(error);
                }
                match delays.next() {
                    Some(delay) => thread::sleep(*delay),
                    None => return Err(error),
                }
            }
        }
    }
}

/// [`Command::spawn`], retried while the kernel refuses with `ETXTBSY`.
pub fn child(command: &mut Command) -> io::Result<Child> {
    retry_busy(|| command.spawn())
}

/// [`Command::status`], retried while the kernel refuses with `ETXTBSY`.
pub fn status(command: &mut Command) -> io::Result<ExitStatus> {
    retry_busy(|| command.status())
}

/// [`Command::output`], retried while the kernel refuses with `ETXTBSY`.
///
/// Only the spawn is retried: a command that ran is never run a second time.
/// Both streams are captured and stdin is `/dev/null`, which is what
/// [`Command::output`] does, so a caller that wants anything else builds the
/// child with [`child`] instead.
pub fn output(command: &mut Command) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let spawned = child(command)?;
    spawned.wait_with_output()
}

/// The deadline for a local helper call (`git rev-parse`, `gh auth status`).
pub const LOCAL_TIMEOUT: Duration = Duration::from_secs(60);

/// How often [`output_timeout`] looks at the child.
const POLL: Duration = Duration::from_millis(20);

/// How long [`output_timeout`] waits for the pipes to drain once the child is
/// gone, so a descendant that kept a pipe open cannot hold the caller.
const DRAIN_GRACE: Duration = Duration::from_millis(500);

/// A reader thread's answer: what it read.
type Drained = mpsc::Receiver<Vec<u8>>;

/// Reads `pipe` to the end on its own thread.
fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> Drained {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut buffer);
        }
        let _ = send.send(buffer);
    });
    receive
}

/// How long a child gets to clean up after `TERM` before it is killed.
///
/// git removes its `index.lock` and friends on `TERM`; a `KILL` leaves them.
const TERM_GRACE: Duration = Duration::from_secs(2);

/// Sends `signal` to the process group `child` leads. Best effort.
#[cfg(unix)]
fn signal_group(child: &Child, signal: &str) {
    for program in ["/bin/kill", "/usr/bin/kill"] {
        if std::path::Path::new(program).is_file() {
            let group = format!("-{}", child.id());
            let mut command = Command::new(program);
            command
                .args([signal, "--", group.as_str()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ = status(&mut command);
            break;
        }
    }
}

/// Stops `child` and, on unix, the process group it leads, then reaps it.
///
/// `TERM` first, so a child that cleans up after itself (git, with its lock
/// files) can; after [`TERM_GRACE`] whatever is left is killed.
fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        signal_group(child, "-TERM");
        let deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                // The leader is gone; a descendant may not be.
                signal_group(child, "-KILL");
                return;
            }
            thread::sleep(POLL);
        }
        signal_group(child, "-KILL");
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// [`output`] with a deadline.
///
/// The child leads its own process group. When `timeout` passes, the whole
/// group is killed and reaped, and the call returns an [`io::ErrorKind::TimedOut`]
/// error, so a hung `git` or `gh` fails one step instead of stopping the
/// caller for ever. The pipes are read on threads, so a child that prints more
/// than a pipe holds cannot deadlock, and a descendant that outlives the child
/// with a pipe open delays the return by at most half a second.
pub fn output_timeout(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = child(command)?;
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                kill_tree(&mut child);
                return Err(error);
            }
        }
        if Instant::now() >= deadline {
            kill_tree(&mut child);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out after {}s", timeout.as_secs()),
            ));
        }
        thread::sleep(POLL);
    };
    Ok(Output {
        status,
        stdout: out.recv_timeout(DRAIN_GRACE).unwrap_or_default(),
        stderr: err.recv_timeout(DRAIN_GRACE).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::cell::Cell;

    /// A timed-out child gets `TERM` before `KILL`, so it can clean up.
    #[cfg(unix)]
    #[test]
    fn a_timed_out_child_is_told_to_stop_before_it_is_killed() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let marker = dir.path().join("cleaned");
        let script = format!(
            "trap 'touch {}; exit 0' TERM; echo ready; while true; do sleep 0.05; done",
            marker.display()
        );
        let mut command = Command::new("sh");
        command.args(["-c", script.as_str()]);
        let err = output_timeout(&mut command, Duration::from_millis(700)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(marker.exists(), "the child never saw TERM");
    }

    /// The error the kernel returns for a file that is open for writing.
    fn busy() -> io::Error {
        io::Error::from_raw_os_error(26)
    }

    #[test]
    fn a_busy_spawn_is_retried_until_it_succeeds() {
        let attempts = Cell::new(0_u32);
        let outcome = retry_busy(|| {
            attempts.set(attempts.get() + 1);
            if attempts.get() < 3 {
                Err(busy())
            } else {
                Ok("ran")
            }
        });
        assert_eq!(outcome.unwrap(), "ran");
        assert_eq!(attempts.get(), 3, "two busy refusals, then the run");
    }

    #[test]
    fn a_spawn_that_stays_busy_returns_the_last_busy_error() {
        let attempts = Cell::new(0_u32);
        let outcome: io::Result<()> = retry_busy(|| {
            attempts.set(attempts.get() + 1);
            Err(busy())
        });
        let error = outcome.expect_err("a spawn that never stops being busy must fail");
        assert_eq!(error.raw_os_error(), Some(26), "{error}");
        assert_eq!(
            attempts.get(),
            u32::try_from(BUSY_RETRY_DELAYS.len()).unwrap() + 1,
            "one attempt plus one per backoff"
        );
    }

    #[test]
    fn another_error_is_not_retried() {
        let attempts = Cell::new(0_u32);
        let outcome: io::Result<()> = retry_busy(|| {
            attempts.set(attempts.get() + 1);
            Err(io::Error::from(io::ErrorKind::NotFound))
        });
        assert_eq!(
            outcome.expect_err("a missing program must fail").kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(attempts.get(), 1, "only a busy file is worth retrying");
    }

    #[test]
    fn a_first_try_that_works_is_not_attempted_twice() {
        let attempts = Cell::new(0_u32);
        let outcome = retry_busy(|| {
            attempts.set(attempts.get() + 1);
            Ok(7)
        });
        assert_eq!(outcome.unwrap(), 7);
        assert_eq!(attempts.get(), 1, "a spawn that works must not be retried");
    }

    #[test]
    fn the_retry_budget_is_the_documented_five_tries() {
        assert_eq!(
            BUSY_RETRY_DELAYS,
            [
                Duration::from_millis(10),
                Duration::from_millis(20),
                Duration::from_millis(40),
                Duration::from_millis(80),
            ]
        );
    }

    /// A real spawn through the helper: both streams are captured and stdin is
    /// closed, so a program that reads stdin sees end-of-file at once.
    #[cfg(unix)]
    #[test]
    fn output_captures_both_streams_and_closes_stdin() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo out; echo err >&2; cat"]);
        let output = output(&mut command).expect("a real shell must run");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "out\n");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "err\n");
    }

    #[test]
    fn a_command_that_outlives_its_deadline_is_killed() {
        let started = Instant::now();
        let mut command = Command::new("sleep");
        command.arg("30");
        let error = output_timeout(&mut command, Duration::from_millis(200))
            .expect_err("a sleep that outlives the deadline must time out");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_command_inside_its_deadline_returns_its_output() {
        let mut command = Command::new("echo");
        command.arg("hi");
        let output = output_timeout(&mut command, Duration::from_secs(10)).unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "hi");
    }
}
