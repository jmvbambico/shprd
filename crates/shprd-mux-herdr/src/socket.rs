//! A persistent connection to the host's socket for the calls a pass makes
//! most (A21): agent state, pane and tab and workspace lists, a pane's screen,
//! its process info and the snapshot.
//!
//! Every such call used to start a `herdr` process. Here one connection is kept
//! and each call is one request line and one reply line on it. Anything that
//! goes wrong (no socket, a refused connection, a silent host, a broken link)
//! drops the connection and hands the call back to the CLI, so the CLI stays
//! the single way to do everything and the rare verbs never leave it.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::HerdrMux;
use crate::cli::Answer;

/// How long a request line may take to write or a reply to arrive.
const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// The longest reply line accepted.
const MAX_REPLY: u64 = 16 << 20;

/// How long the CLI carries every call after the socket failed.
const BACKOFF: Duration = Duration::from_secs(10);

/// How many stale replies (to a request that timed out) are skipped before the
/// link is given up on.
const MAX_SKIPPED: usize = 4;

/// What a CLI call asks for, as a socket method with its params, and whether
/// the CLI prints the whole reply object or only a screen's text.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Request {
    pub(crate) method: &'static str,
    pub(crate) params: Value,
    /// `pane read` prints the screen, not the reply object.
    pub(crate) prints_text: bool,
}

/// The socket request for a CLI `args`, for the verbs this module serves.
///
/// `None` for every other verb, and for a flag this mapping does not know, so a
/// call it cannot translate exactly is left to the CLI.
pub(crate) fn request_for(args: &[&str]) -> Option<Request> {
    let json = |method, params| Request {
        method,
        params,
        prints_text: false,
    };
    match args {
        ["api", "snapshot"] => Some(json("session.snapshot", json!({}))),
        ["workspace", "list"] => Some(json("workspace.list", json!({}))),
        ["agent", "get", target] => Some(json("agent.get", json!({"target": target}))),
        ["pane", "process-info", "--pane", pane] => {
            Some(json("pane.process_info", json!({"pane_id": pane})))
        }
        ["pane", "list", "--workspace", id] => Some(json("pane.list", json!({"workspace_id": id}))),
        ["tab", "list", "--workspace", id] => Some(json("tab.list", json!({"workspace_id": id}))),
        ["pane", "read", pane, "--lines", lines, "--source", source] => {
            let lines: u32 = lines.parse().ok()?;
            Some(Request {
                method: "pane.read",
                params: json!({
                    "pane_id": pane,
                    "lines": lines,
                    "source": source,
                    "format": "text",
                    "strip_ansi": true,
                }),
                prints_text: true,
            })
        }
        _ => None,
    }
}

/// The connection this adapter keeps, and the next request id.
#[derive(Debug, Default)]
pub(crate) struct Link {
    stream: Option<BufReader<UnixStream>>,
    /// After a failure the socket is left alone until this time, so a host
    /// that accepts and never answers costs one timeout, not one per call.
    retry_at: Option<std::time::Instant>,
    next: AtomicU64,
}

impl HerdrMux {
    /// Answer `args` over the persistent socket, or `None` when the call is not
    /// one this serves or the socket would not carry it (the caller then runs
    /// the CLI).
    pub(crate) fn socket_answer(&self, args: &[&str]) -> Option<Answer> {
        let request = request_for(args)?;
        let reply = self.socket_call(&request)?;
        answer_from(&request, &reply)
    }

    /// One request and its reply on the kept connection, connecting first when
    /// there is none. Any failure drops the connection.
    ///
    /// The link's lock is held only to take the connection out and to put it
    /// back, never across the I/O: a silent host makes the one call that is
    /// waiting on it wait one timeout, and every other call still finds the
    /// lock free (a caller that finds the connection in use makes its own).
    fn socket_call(&self, request: &Request) -> Option<Value> {
        let path = self.socket_path().ok()?;
        let (taken, id) = {
            let mut held = self.link.lock().unwrap_or_else(|e| e.into_inner());
            if held
                .retry_at
                .is_some_and(|at| std::time::Instant::now() < at)
            {
                return None;
            }
            let id = format!("shprd:{}", held.next.fetch_add(1, Ordering::Relaxed));
            (held.stream.take(), id)
        };
        let line = format!(
            "{}\n",
            json!({"id": id, "method": request.method, "params": request.params})
        );
        // A kept connection may have been closed by the host since the last
        // reply (herdr hangs up after each one). A hang-up on a reused
        // connection is not a failure: reconnect once and resend, with no
        // back-off. Only a fresh connection that fails starts the back-off.
        if let Some(mut stream) = taken {
            match exchange(&mut stream, &line, &id) {
                Exchange::Done(value) => return Some(self.keep(stream, value)),
                Exchange::Closed => {}
                Exchange::Failed => {
                    self.link_failed();
                    return None;
                }
            }
        }
        let connected = UnixStream::connect(path).ok().and_then(|stream| {
            stream.set_write_timeout(Some(IO_TIMEOUT)).ok()?;
            stream.set_read_timeout(Some(IO_TIMEOUT)).ok()?;
            Some(BufReader::new(stream))
        });
        let Some(mut stream) = connected else {
            self.link_failed();
            return None;
        };
        match exchange(&mut stream, &line, &id) {
            Exchange::Done(value) => Some(self.keep(stream, value)),
            Exchange::Closed | Exchange::Failed => {
                self.link_failed();
                None
            }
        }
    }

    /// Put a working connection back for the next call.
    fn keep(&self, stream: BufReader<UnixStream>, value: Value) -> Value {
        let mut held = self.link.lock().unwrap_or_else(|e| e.into_inner());
        if held.stream.is_none() {
            held.stream = Some(stream);
        }
        value
    }

    /// Drop the kept connection and leave the socket alone for a while.
    fn link_failed(&self) {
        let mut held = self.link.lock().unwrap_or_else(|e| e.into_inner());
        held.stream = None;
        held.retry_at = Some(std::time::Instant::now() + BACKOFF);
    }
}

/// How one request on one connection ended.
enum Exchange {
    Done(Value),
    /// The host had hung up (a broken pipe, a reset, or end of file before any
    /// reply byte): worth one reconnect.
    Closed,
    /// A timeout, a bad reply or an oversize line: no resend.
    Failed,
}

/// Write `line` and read the reply whose id is `id`.
fn exchange(stream: &mut BufReader<UnixStream>, line: &str, id: &str) -> Exchange {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    if let Err(error) = stream.get_mut().write_all(line.as_bytes()) {
        return match error.kind() {
            BrokenPipe | ConnectionReset | ConnectionAborted => Exchange::Closed,
            _ => Exchange::Failed,
        };
    }
    for skipped in 0..=MAX_SKIPPED {
        let mut reply = String::new();
        match stream.by_ref().take(MAX_REPLY).read_line(&mut reply) {
            Ok(0) if skipped == 0 => return Exchange::Closed,
            Ok(0) => return Exchange::Failed,
            Ok(_) => {}
            Err(error) => {
                return match error.kind() {
                    ConnectionReset | ConnectionAborted | UnexpectedEof | BrokenPipe
                        if skipped == 0 =>
                    {
                        Exchange::Closed
                    }
                    _ => Exchange::Failed,
                };
            }
        }
        if !reply.ends_with('\n') {
            return Exchange::Failed;
        }
        let Ok(value) = serde_json::from_str::<Value>(reply.trim()) else {
            return Exchange::Failed;
        };
        if value.get("id").and_then(Value::as_str) == Some(id) {
            return Exchange::Done(value);
        }
    }
    Exchange::Failed
}

/// What the CLI would have printed for `reply`.
fn answer_from(request: &Request, reply: &Value) -> Option<Answer> {
    // Herdr's schema (protocol 22): a reply is `{id, result: {type, ..}}` or
    // `{id, error: {code, message}}`. An error (an unknown method, refused
    // params, a missing pane) and any shape that is not a result go to the CLI,
    // which words the failure the way every caller already reads it.
    if reply.get("error").is_some() {
        return None;
    }
    reply.get("result").filter(|result| result.is_object())?;
    if request.prints_text {
        // `pane_read` carries `read.text` (PaneReadResult).
        let text = reply.pointer("/result/read/text").and_then(Value::as_str)?;
        return Some(Answer {
            stdout: text.to_string(),
            stderr: String::new(),
            ok: true,
        });
    }
    Some(Answer {
        stdout: format!("{reply}\n"),
        stderr: String::new(),
        ok: true,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    /// A fake host: counts connections, answers each request line with
    /// `reply(method)`, and drops a connection after `per_connection` requests.
    fn host(
        dir: &std::path::Path,
        per_connection: usize,
        reply: fn(&str, &Value) -> Value,
    ) -> (std::path::PathBuf, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let path = dir.join("h.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let (c, r) = (connections.clone(), requests.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                c.fetch_add(1, Ordering::SeqCst);
                let r = r.clone();
                std::thread::spawn(move || {
                    let mut writer = stream.try_clone().unwrap();
                    let mut lines = BufReader::new(stream);
                    for _ in 0..per_connection {
                        let mut line = String::new();
                        if lines.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        r.fetch_add(1, Ordering::SeqCst);
                        let request: Value = serde_json::from_str(&line).unwrap();
                        let mut out =
                            reply(request["method"].as_str().unwrap(), &request["params"]);
                        out["id"] = request["id"].clone();
                        writeln!(writer, "{out}").unwrap();
                    }
                });
            }
        });
        (path, connections, requests)
    }

    fn answers(method: &str, params: &Value) -> Value {
        match method {
            "pane.read" => json!({"result": {"type": "pane_read", "read": {
                "pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1",
                "source": "recent", "format": "text", "text": "hello\n",
                "revision": 1, "truncated": false}}}),
            "agent.get" if params["target"] == "nope" => {
                json!({"error": {"code": "agent_not_found", "message": "no agent"}})
            }
            _ => json!({"result": {"type": "agent_info", "agent": {"agent_status": "working"}}}),
        }
    }

    /// A mux whose `herdr` binary cannot run: any fork would fail the call.
    fn mux(socket: &std::path::Path) -> HerdrMux {
        HerdrMux::with_bin("/nonexistent/herdr-must-not-run")
            .with_environment(socket, "/nonexistent/home")
    }

    /// A21: many calls, one connection, no process. Before: one `herdr`
    /// process per call (50 forks for these 50 calls).
    #[test]
    fn many_calls_share_one_connection_and_start_no_process() {
        let dir = tempfile::tempdir().unwrap();
        let (path, connections, requests) = host(dir.path(), usize::MAX, answers);
        let mux = mux(&path);
        for _ in 0..25 {
            let state = mux.state_of(&shprd_mux::PaneId::new("w1:p1")).unwrap();
            assert_eq!(state, shprd_mux::AgentState::Working);
            let screen = mux.read_pane(&shprd_mux::PaneId::new("w1:p1"), 20).unwrap();
            assert_eq!(screen, "hello");
        }
        assert_eq!(connections.load(Ordering::SeqCst), 1, "one connection");
        assert_eq!(requests.load(Ordering::SeqCst), 50, "no process forked");
    }

    /// A mux whose `herdr` binary is a script that prints `stdout` and exits 1,
    /// the CLI's own refusal.
    fn cli_refusing(dir: &std::path::Path, socket: &std::path::Path, stdout: &str) -> HerdrMux {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("herdr-cli");
        std::fs::write(
            &bin,
            format!("#!/bin/sh\ncat <<'EOF'\n{stdout}\nEOF\nexit 1\n"),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        HerdrMux::with_bin(&bin).with_environment(socket, "/nonexistent/home")
    }

    /// An error reply is not trusted to mean the same as the CLI's: the call
    /// falls back to the CLI, which keeps `agent_not_found` meaning Unknown.
    #[test]
    fn a_hosts_refusal_falls_back_to_the_cli_and_keeps_its_meaning() {
        let dir = tempfile::tempdir().unwrap();
        let (path, _, requests) = host(dir.path(), usize::MAX, answers);
        let refusal = r#"{"error":{"code":"agent_not_found","message":"no agent"}}"#;
        let state = cli_refusing(dir.path(), &path, refusal)
            .state_of(&shprd_mux::PaneId::new("nope"))
            .unwrap();
        assert_eq!(state, shprd_mux::AgentState::Unknown);
        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "the socket was asked first"
        );
    }

    /// A host that does not know a method (an older or newer herdr) answers an
    /// error; the call goes to the CLI instead of failing.
    #[test]
    fn an_unknown_method_error_falls_back_to_the_cli() {
        let dir = tempfile::tempdir().unwrap();
        let (path, _, _) = host(
            dir.path(),
            usize::MAX,
            |_, _| json!({"error": {"code": "unknown_method", "message": "no such method"}}),
        );
        let cli =
            r#"{"id":"cli","result":{"type":"agent_info","agent":{"agent_status":"working"}}}"#;
        // The script exits 0 here so its answer is a success.
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.path().join("herdr-ok");
        std::fs::write(&bin, format!("#!/bin/sh\ncat <<'EOF'\n{cli}\nEOF\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mux = HerdrMux::with_bin(&bin).with_environment(&path, "/nonexistent/home");
        let state = mux.state_of(&shprd_mux::PaneId::new("w1:p1")).unwrap();
        assert_eq!(state, shprd_mux::AgentState::Working);
    }

    /// A reply that is not the schema's shape is not answered from the socket.
    #[test]
    fn a_reply_of_an_unexpected_shape_is_left_to_the_cli() {
        let read =
            request_for(&["pane", "read", "p", "--lines", "5", "--source", "recent"]).unwrap();
        // `pane_read` without `read.text`, and a reply with no result at all.
        assert!(answer_from(&read, &json!({"id": "1", "result": {"type": "pane_read"}})).is_none());
        assert!(answer_from(&read, &json!({"id": "1"})).is_none());
        // The schema's shape: PaneReadResult.
        let ok = json!({"id": "1", "result": {"type": "pane_read", "read": {
            "pane_id": "p", "workspace_id": "w", "tab_id": "t", "source": "recent",
            "format": "text", "text": "hi", "revision": 1, "truncated": false}}});
        assert_eq!(answer_from(&read, &ok).unwrap().stdout, "hi");
    }

    /// MA3: herdr hangs up after each reply. Three calls in a row are all
    /// served over the socket, no process is started, and no back-off starts.
    /// Before: the second call met the dead kept stream and failed, then every
    /// call for 10 s went to the CLI.
    #[test]
    fn a_host_that_hangs_up_after_each_reply_still_serves_every_call() {
        let dir = tempfile::tempdir().unwrap();
        let (path, connections, requests) = host(dir.path(), 1, answers);
        let mux = mux(&path);
        let pane = shprd_mux::PaneId::new("w1:p1");
        for _ in 0..3 {
            assert_eq!(mux.state_of(&pane).unwrap(), shprd_mux::AgentState::Working);
        }
        assert_eq!(requests.load(Ordering::SeqCst), 3);
        assert_eq!(connections.load(Ordering::SeqCst), 3);
        assert!(mux.link.lock().unwrap().retry_at.is_none(), "no back-off");
    }

    /// A host that is gone entirely costs one failed call; the CLI then
    /// carries the calls for a while.
    #[test]
    fn a_dead_host_backs_off_to_the_cli() {
        let dir = tempfile::tempdir().unwrap();
        let mux = mux(&dir.path().join("none.sock"));
        let pane = shprd_mux::PaneId::new("w1:p1");
        assert!(mux.state_of(&pane).is_err());
        assert!(mux.link.lock().unwrap().retry_at.is_some());
    }

    /// A silent host holds one call for one timeout, not the link: while that
    /// call waits, the lock is free and another call is not queued behind it.
    #[test]
    fn a_silent_host_does_not_hold_the_link_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.sock");
        let listener = UnixListener::bind(&path).unwrap();
        // Accepts and never answers; keeps the streams open.
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            for stream in listener.incoming().flatten() {
                kept.push(stream);
            }
        });
        let mux = Arc::new(mux(&path));
        let waiting = {
            let mux = mux.clone();
            std::thread::spawn(move || {
                let started = std::time::Instant::now();
                let _ = mux.state_of(&shprd_mux::PaneId::new("w1:p1"));
                started.elapsed()
            })
        };
        std::thread::sleep(Duration::from_millis(500));
        // Before the fix the lock was held for the whole wait and this failed.
        let started = std::time::Instant::now();
        assert!(
            mux.link.try_lock().is_ok(),
            "link lock held across the wait"
        );
        assert!(started.elapsed() < Duration::from_millis(100));
        let held_for = waiting.join().unwrap();
        assert!(held_for < Duration::from_secs(4), "{held_for:?}");
    }

    #[test]
    fn a_verb_the_socket_does_not_serve_is_left_to_the_cli() {
        assert_eq!(request_for(&["pane", "close", "w1:p1"]), None);
        assert_eq!(request_for(&["pane", "read", "p", "--follow"]), None);
        assert_eq!(
            request_for(&["agent", "get", "w1:p1"]).unwrap().method,
            "agent.get"
        );
    }
}
