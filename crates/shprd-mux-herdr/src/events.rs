//! Events: herdr's socket `events.subscribe` when the probe says the server
//! answers it, and `herdr api snapshot` polling plus a diff otherwise.
//!
//! The stream path connects to the TUI socket, subscribes to pane exits and,
//! per pane in the current snapshot, agent status changes, and turns what
//! arrives into [`MuxEvent`]s. A missing socket, a server the probe did not
//! see answering `events.subscribe`, or a stream that fails before it is
//! acknowledged falls back to the poll path, which reports what changed between
//! two snapshots: an agent whose status word changed, and a pane that
//! disappeared. Agent output is not part of either path: it stays on
//! `pane.read` polling.
//!
//! Either way events are hints (see
//! [`shprd_mux::Capabilities::resumable_events`], `false` here): a stream
//! lives for one wait, so events between two waits are lost, and the
//! orchestrator still polls state before it acts.

use serde_json::Value;
use shprd_mux::{MuxError, MuxEvent, PaneId, Result};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::sync::MutexGuard;
use std::time::{Duration, Instant};

use crate::HerdrMux;
use crate::panes::map_status;

/// How long to wait between two snapshots while [`crate::HerdrMux::poll_events`]
/// waits for something to happen.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// How often a live stream re-reads the pane list, to subscribe to panes that
/// were created after the stream started.
const PANE_REFRESH: Duration = Duration::from_secs(2);

/// The longest line read from the event stream; a longer one is not an event.
const MAX_LINE: u64 = 1 << 20;

/// How long a write to the event socket may take.
const STREAM_IO_TIMEOUT: Duration = Duration::from_secs(3);

/// What one line from the event stream means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StreamLine {
    /// The reply to `events.subscribe`: the stream is live.
    Acknowledged,
    /// An event this adapter reports.
    Event(MuxEvent),
    /// Something this adapter does not report (a tab focused, ...).
    Ignored,
}

/// Read one line of the `events.subscribe` stream.
///
/// Errors when the line is an error reply (the subscribe was refused) or not
/// JSON at all.
pub(crate) fn parse_stream_line(line: &str) -> Result<StreamLine> {
    let value: Value = serde_json::from_str(line.trim())
        .map_err(|error| MuxError::command("read event", format!("not JSON: {error}")))?;
    if let Some(error) = value.get("error") {
        let message = error.get("message").and_then(Value::as_str).unwrap_or("");
        return Err(MuxError::command("subscribe to events", message));
    }
    if value.get("result").is_some() {
        return Ok(StreamLine::Acknowledged);
    }
    let kind = value.get("event").and_then(Value::as_str).unwrap_or("");
    let data = value.get("data").unwrap_or(&Value::Null);
    let pane = data.get("pane_id").and_then(Value::as_str);
    Ok(match (kind, pane) {
        ("pane_agent_status_changed", Some(pane)) => {
            match data.get("agent_status").and_then(Value::as_str) {
                Some(status) => StreamLine::Event(MuxEvent::AgentState {
                    pane: PaneId::new(pane),
                    state: map_status(status),
                }),
                None => StreamLine::Ignored,
            }
        }
        ("pane_exited" | "pane_closed", Some(pane)) => StreamLine::Event(MuxEvent::PaneExited {
            pane: PaneId::new(pane),
        }),
        _ => StreamLine::Ignored,
    })
}

/// The `events.subscribe` request for `panes`.
pub(crate) fn subscribe_request(panes: &[String]) -> String {
    let mut subscriptions = vec![
        serde_json::json!({"type": "pane.exited"}),
        serde_json::json!({"type": "pane.closed"}),
    ];
    subscriptions.extend(
        panes
            .iter()
            .map(|pane| serde_json::json!({"type": "pane.agent_status_changed", "pane_id": pane})),
    );
    let request = serde_json::json!({
        "id": "shprd:events",
        "method": "events.subscribe",
        "params": {"subscriptions": subscriptions},
    });
    format!("{request}\n")
}

/// The part of a snapshot this adapter remembers: each pane's reported status.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Snapshot {
    /// Pane id to the status word herdr reported for it.
    pub(crate) panes: BTreeMap<String, String>,
}

impl Snapshot {
    /// Read `panes[]` out of a `session_snapshot` result.
    pub(crate) fn from_result(result: &Value) -> Result<Self> {
        let snapshot = result.get("snapshot").ok_or_else(|| {
            MuxError::command("read snapshot", "herdr answered without a snapshot")
        })?;
        let panes = snapshot
            .get("panes")
            .and_then(Value::as_array)
            .ok_or_else(|| MuxError::command("read snapshot", "herdr answered without panes"))?;
        let mut seen = Self::default();
        for pane in panes {
            let (Some(id), Some(status)) = (
                pane.get("pane_id").and_then(Value::as_str),
                pane.get("agent_status").and_then(Value::as_str),
            ) else {
                continue;
            };
            seen.panes.insert(id.to_string(), status.to_string());
        }
        Ok(seen)
    }

    /// What changed between `previous` and `self`.
    ///
    /// Panes are compared in id order so the event list is stable; a pane that
    /// vanished can only be "its agent is gone", which is what
    /// [`MuxEvent::PaneExited`] means.
    pub(crate) fn changes_from(&self, previous: &Snapshot) -> Vec<MuxEvent> {
        let mut events = Vec::new();
        for (pane, status) in &self.panes {
            match previous.panes.get(pane) {
                Some(before) if before == status => {}
                _ => events.push(MuxEvent::AgentState {
                    pane: PaneId::new(pane.clone()),
                    state: map_status(status),
                }),
            }
        }
        for pane in previous.panes.keys() {
            if !self.panes.contains_key(pane) {
                events.push(MuxEvent::PaneExited {
                    pane: PaneId::new(pane.clone()),
                });
            }
        }
        events
    }
}

impl HerdrMux {
    /// One live snapshot from herdr.
    fn snapshot(&self) -> Result<Snapshot> {
        let result = self.call("read snapshot", &["api", "snapshot"])?;
        Snapshot::from_result(&result)
    }

    /// One live snapshot over the TUI socket, without starting a `herdr`
    /// process; the process is the fallback when the socket does not answer.
    fn snapshot_fast(&self) -> Result<Snapshot> {
        if let Some(snapshot) = self.socket_snapshot() {
            return Ok(snapshot);
        }
        self.snapshot()
    }

    /// Ask the socket for `session.snapshot` on a short connection of its own.
    fn socket_snapshot(&self) -> Option<Snapshot> {
        let path = self.socket_path().ok()?;
        let mut stream = UnixStream::connect(path).ok()?;
        stream.set_write_timeout(Some(STREAM_IO_TIMEOUT)).ok()?;
        stream.set_read_timeout(Some(STREAM_IO_TIMEOUT)).ok()?;
        stream
            .write_all(
                b"{\"id\":\"shprd:snapshot\",\"method\":\"session.snapshot\",\"params\":{}}\n",
            )
            .ok()?;
        let mut line = String::new();
        use std::io::Read as _;
        BufReader::new(stream)
            .take(MAX_LINE * 16)
            .read_line(&mut line)
            .ok()?;
        let value: Value = serde_json::from_str(line.trim()).ok()?;
        Snapshot::from_result(value.get("result")?).ok()
    }

    /// A stream on the TUI socket subscribed to pane exits only, acknowledged
    /// and ready to read; `None` when the server does not stream, the socket is
    /// missing or the subscription is refused. It is what lets an exit wait
    /// block on the host instead of starting a `herdr` process every 250 ms
    /// (A21).
    pub(crate) fn exit_stream(&self) -> Option<BufReader<UnixStream>> {
        if !self.detected().is_some_and(|probe| probe.events_subscribe) {
            return None;
        }
        let path = self.socket_path().ok()?;
        let mut stream = UnixStream::connect(path).ok()?;
        stream.set_write_timeout(Some(STREAM_IO_TIMEOUT)).ok()?;
        stream.set_read_timeout(Some(STREAM_IO_TIMEOUT)).ok()?;
        stream.write_all(subscribe_request(&[]).as_bytes()).ok()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        use std::io::Read as _;
        (&mut reader).take(MAX_LINE).read_line(&mut line).ok()?;
        match parse_stream_line(&line) {
            Ok(StreamLine::Acknowledged) => Some(reader),
            _ => None,
        }
    }
}

/// Waits up to `wait` on an [`HerdrMux::exit_stream`] for `pane` to exit or
/// close: `Some(true)` when it did, `Some(false)` when the time ran out, and
/// `None` when the stream failed and the caller should poll instead.
pub(crate) fn exit_event_within(
    reader: &mut BufReader<UnixStream>,
    pane: &PaneId,
    wait: Duration,
) -> Option<bool> {
    use std::io::Read as _;
    let deadline = Instant::now() + wait;
    let mut line = String::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Some(false);
        }
        reader.get_ref().set_read_timeout(Some(remaining)).ok()?;
        match reader.take(MAX_LINE).read_line(&mut line) {
            Ok(0) => return None,
            Ok(_) if !line.ends_with('\n') => {
                if line.len() as u64 >= MAX_LINE {
                    return None;
                }
            }
            Ok(_) => {
                let parsed = parse_stream_line(&line);
                line.clear();
                if let Ok(StreamLine::Event(MuxEvent::PaneExited { pane: gone })) = parsed
                    && gone == *pane
                {
                    return Some(true);
                }
            }
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Some(false);
            }
            Err(_) => return None,
        }
    }
}

impl HerdrMux {
    /// Pretend the probe saw this server (tests only).
    #[cfg(test)]
    pub(crate) fn set_detected_for_test(&self, probe: crate::Probe) {
        let at = std::time::Instant::now();
        match self.probed.lock() {
            Ok(mut slot) => *slot = Some((probe, at)),
            Err(poisoned) => *poisoned.into_inner() = Some((probe, at)),
        }
    }

    /// The remembered snapshot, recovering from a poisoned lock instead of
    /// panicking: a previous caller's panic must not stop the event pump.
    fn seen(&self) -> MutexGuard<'_, Option<Snapshot>> {
        match self.seen.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Poll until something changed or `timeout` expires.
    ///
    /// The first call ever only records a baseline and reports nothing, because
    /// "the state of every pane at startup" is not a change; it still waits out
    /// the timeout so the caller's contract ("wait up to `timeout`") holds.
    pub(crate) fn poll_events(&self, timeout: Duration) -> Result<Vec<MuxEvent>> {
        if self.detected().is_some_and(|probe| probe.events_subscribe)
            && let Some(events) = self.stream_events(timeout)
        {
            return Ok(events);
        }
        self.poll_snapshots(timeout)
    }

    /// Wait up to `timeout` on the socket stream. `None` means the stream was
    /// not usable (no socket, refused, closed before it was acknowledged) and
    /// the caller should poll instead.
    fn stream_events(&self, timeout: Duration) -> Option<Vec<MuxEvent>> {
        let path = self.socket_path().ok()?;
        let baseline = self.snapshot_fast().ok()?;
        // What changed between the last wait's snapshot and this one is not lost
        // to the stream: it is reported now, as the poll path would.
        let missed = {
            let mut seen = self.seen();
            let missed = seen
                .as_ref()
                .map(|previous| baseline.changes_from(previous))
                .unwrap_or_default();
            *seen = Some(baseline.clone());
            missed
        };
        if !missed.is_empty() {
            return Some(missed);
        }
        let panes: Vec<String> = baseline.panes.keys().cloned().collect();
        let mut stream = UnixStream::connect(path).ok()?;
        stream.set_write_timeout(Some(STREAM_IO_TIMEOUT)).ok()?;
        stream
            .write_all(subscribe_request(&panes).as_bytes())
            .ok()?;
        let deadline = Instant::now() + timeout;
        let mut reader = BufReader::new(stream);
        let mut acknowledged = false;
        let mut events = Vec::new();
        let mut line = String::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            // After the first event, only drain what already arrived; before
            // it, wake now and then to look for panes the stream has no
            // subscription for.
            let wait = if events.is_empty() {
                remaining.min(PANE_REFRESH)
            } else {
                remaining.min(Duration::from_millis(20))
            };
            if wait.is_zero() {
                break;
            }
            reader.get_ref().set_read_timeout(Some(wait)).ok()?;
            // A line cut by a read timeout stays in `line` and is finished by
            // the next read; only a whole line is parsed and cleared.
            use std::io::Read as _;
            match (&mut reader).take(MAX_LINE).read_line(&mut line) {
                Ok(0) => break,
                Ok(_) if !line.ends_with('\n') && line.len() as u64 >= MAX_LINE => {
                    // No newline in a megabyte: not an event stream.
                    if !acknowledged {
                        return None;
                    }
                    break;
                }
                Ok(_) if !line.ends_with('\n') => {}
                Ok(_) => {
                    let parsed = parse_stream_line(&line);
                    line.clear();
                    match parsed {
                        Ok(StreamLine::Acknowledged) => acknowledged = true,
                        Ok(StreamLine::Event(event)) if acknowledged => events.push(event),
                        Ok(_) => {}
                        Err(_) if !acknowledged => return None,
                        Err(_) => {}
                    }
                }
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    if !events.is_empty() || !acknowledged {
                        break;
                    }
                    // A pane created after the subscription has no status
                    // subscription: report it like the poll path does and
                    // end the wait, so the next wait subscribes to it too.
                    if let Ok(current) = self.snapshot_fast() {
                        let fresh: Vec<MuxEvent> = current
                            .changes_from(&baseline)
                            .into_iter()
                            .filter(|event| match event {
                                MuxEvent::AgentState { pane, .. } => {
                                    !baseline.panes.contains_key(pane.as_str())
                                }
                                _ => false,
                            })
                            .collect();
                        if !fresh.is_empty() {
                            events = fresh;
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        if !events.is_empty() {
            // What was just reported must not be reported again by the next
            // wait's diff against the remembered snapshot.
            if let Ok(now) = self.snapshot_fast() {
                *self.seen() = Some(now);
            }
        }
        (acknowledged || !events.is_empty()).then_some(events)
    }

    /// Poll snapshots until something changed or `timeout` expires.
    fn poll_snapshots(&self, timeout: Duration) -> Result<Vec<MuxEvent>> {
        let started = Instant::now();
        loop {
            let current = self.snapshot()?;
            let events = {
                let mut previous = self.seen();
                let events = previous
                    .as_ref()
                    .map(|previous| current.changes_from(previous))
                    .unwrap_or_default();
                *previous = Some(current);
                events
            };
            if !events.is_empty() {
                return Ok(events);
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Ok(Vec::new());
            }
            std::thread::sleep(POLL_INTERVAL.min(remaining));
        }
    }
}

#[cfg(test)]
mod tests {
    // Tests may panic: a failed assertion is the point.
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use shprd_mux::AgentState;
    use std::io::{BufRead, BufReader, Write};

    const SNAPSHOT: &str = include_str!("../tests/fixtures/snapshot.json");

    fn snapshot() -> Snapshot {
        let value: Value = serde_json::from_str(SNAPSHOT).unwrap();
        Snapshot::from_result(&value["result"]).unwrap()
    }

    fn with_status(mut snapshot: Snapshot, pane: &str, status: &str) -> Snapshot {
        snapshot.panes.insert(pane.to_string(), status.to_string());
        snapshot
    }

    #[test]
    fn every_pane_in_the_snapshot_is_remembered_with_its_status() {
        let seen = snapshot();
        assert_eq!(seen.panes.len(), 5);
        assert_eq!(seen.panes.get("w1:p1").map(String::as_str), Some("working"));
        assert_eq!(seen.panes.get("w2:p1").map(String::as_str), Some("unknown"));
    }

    #[test]
    fn an_unchanged_snapshot_reports_nothing() {
        let seen = snapshot();
        assert!(seen.changes_from(&seen).is_empty());
    }

    #[test]
    fn a_changed_status_is_one_agent_state_event() {
        let before = snapshot();
        let after = with_status(snapshot(), "w1:p1", "idle");
        assert_eq!(
            after.changes_from(&before),
            vec![MuxEvent::AgentState {
                pane: PaneId::new("w1:p1"),
                state: AgentState::Idle,
            }]
        );
    }

    #[test]
    fn a_pane_that_disappeared_has_exited() {
        let before = snapshot();
        let mut after = snapshot();
        after.panes.remove("w2:p1");
        assert_eq!(
            after.changes_from(&before),
            vec![MuxEvent::PaneExited {
                pane: PaneId::new("w2:p1"),
            }]
        );
    }

    #[test]
    fn a_new_pane_reports_the_state_it_appeared_in() {
        let before = snapshot();
        let after = with_status(snapshot(), "w1:p9", "working");
        assert_eq!(
            after.changes_from(&before),
            vec![MuxEvent::AgentState {
                pane: PaneId::new("w1:p9"),
                state: AgentState::Working,
            }]
        );
    }

    #[test]
    fn stream_lines_become_events() {
        let status = r#"{"event":"pane_agent_status_changed","data":{"pane_id":"w1:p1","workspace_id":"w1","agent_status":"idle"}}"#;
        assert_eq!(
            parse_stream_line(status).unwrap(),
            StreamLine::Event(MuxEvent::AgentState {
                pane: PaneId::new("w1:p1"),
                state: AgentState::Idle,
            })
        );
        let closed = r#"{"event":"pane_closed","data":{"pane_id":"w1:p2","workspace_id":"w1"}}"#;
        assert_eq!(
            parse_stream_line(closed).unwrap(),
            StreamLine::Event(MuxEvent::PaneExited {
                pane: PaneId::new("w1:p2")
            })
        );
        assert_eq!(
            parse_stream_line(r#"{"id":"x","result":{"type":"subscription_started"}}"#).unwrap(),
            StreamLine::Acknowledged
        );
        assert_eq!(
            parse_stream_line(r#"{"event":"tab_focused","data":{}}"#).unwrap(),
            StreamLine::Ignored
        );
        assert!(parse_stream_line(r#"{"error":{"code":"x","message":"no"}}"#).is_err());
        assert!(parse_stream_line("nope").is_err());
    }

    /// A fake herdr: `api snapshot` prints the fixture; a fake socket serves
    /// `lines` after the subscribe request (when `subscribes`).
    struct Fake {
        dir: tempfile::TempDir,
        mux: HerdrMux,
        seen_request: std::sync::mpsc::Receiver<String>,
    }

    fn fake(lines: &'static [&'static str]) -> Fake {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let fixture = dir.path().join("snapshot.json");
        std::fs::write(&fixture, SNAPSHOT).unwrap();
        let bin = dir.path().join("herdr");
        std::fs::write(&bin, format!("#!/bin/sh\ncat '{}'\n", fixture.display())).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let socket = dir.path().join("s.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let (tx, seen_request) = std::sync::mpsc::channel();
        let fixture_path = fixture.clone();
        std::thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                if reader.read_line(&mut request).is_err() {
                    continue;
                }
                let mut stream = stream;
                if request.contains("session.snapshot") {
                    let body = std::fs::read_to_string(&fixture_path).unwrap_or_default();
                    let _ = writeln!(stream, "{}", body.replace('\n', ""));
                    continue;
                }
                let _ = tx.send(request);
                for line in lines {
                    let _ = writeln!(stream, "{line}");
                }
                // Hold the stream open like herdr does.
                std::thread::sleep(Duration::from_secs(4));
            }
        });
        let mux = HerdrMux::with_bin(&bin).with_environment(&socket, dir.path());
        Fake {
            dir,
            mux,
            seen_request,
        }
    }

    fn detected(events_subscribe: bool) -> crate::Probe {
        crate::Probe {
            version: "0.9.5".into(),
            protocol: 22,
            events_subscribe,
            events_wait: events_subscribe,
        }
    }

    const ACK: &str = r#"{"id":"shprd:events","result":{"type":"subscription_started"}}"#;
    const EVENT: &str = r#"{"event":"pane_agent_status_changed","data":{"pane_id":"w1:p1","workspace_id":"w1","agent_status":"blocked"}}"#;

    #[test]
    fn with_events_subscribe_the_socket_stream_is_used() {
        let fake = fake(&[ACK, EVENT]);
        fake.mux.set_detected_for_test(detected(true));
        let events = fake.mux.poll_events(Duration::from_secs(2)).unwrap();
        assert_eq!(
            events,
            vec![MuxEvent::AgentState {
                pane: PaneId::new("w1:p1"),
                state: AgentState::Blocked,
            }]
        );
        let request = fake.seen_request.try_recv().unwrap();
        assert!(request.contains("events.subscribe"));
        assert!(request.contains("pane.agent_status_changed"));
        drop(fake.dir);
    }

    #[test]
    fn without_events_subscribe_it_polls_snapshots_and_never_touches_the_socket() {
        let fake = fake(&[ACK, EVENT]);
        fake.mux.set_detected_for_test(detected(false));
        // The fake herdr always prints the same snapshot: nothing changes.
        let events = fake.mux.poll_events(Duration::from_millis(300)).unwrap();
        assert!(events.is_empty());
        assert!(fake.seen_request.try_recv().is_err());
        assert!(fake.mux.seen().is_some(), "the poll path took a baseline");
    }

    #[test]
    fn a_pane_created_during_a_wait_is_reported_so_it_gets_subscribed() {
        let fake = fake(&[ACK]);
        fake.mux.set_detected_for_test(detected(true));
        let fixture = fake.dir.path().join("snapshot.json");
        let mut value: Value = serde_json::from_str(SNAPSHOT).unwrap();
        let panes = value["result"]["snapshot"]["panes"].as_array_mut().unwrap();
        let mut added = panes[0].clone();
        added["pane_id"] = Value::String("w9:p9".into());
        added["agent_status"] = Value::String("working".into());
        panes.push(added);
        let changed = value.to_string();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(2000));
            std::fs::write(fixture, changed).unwrap();
        });
        let events = fake.mux.poll_events(Duration::from_secs(5)).unwrap();
        writer.join().unwrap();
        assert_eq!(
            events,
            vec![MuxEvent::AgentState {
                pane: PaneId::new("w9:p9"),
                state: AgentState::Working,
            }]
        );
    }

    /// A21: an exit wait with a stream blocks on the socket; it starts a
    /// `herdr` process for the first look and the confirming look, not one
    /// every 250 ms.
    #[test]
    fn an_exit_wait_blocks_on_the_socket_instead_of_forking() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls");
        let bin = dir.path().join("herdr");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\necho x >> '{}'\ncase \"$*\" in\n*process-info*) echo '{{\"result\":{{\"process_info\":{{\"foreground_process_group_id\":7}}}}}}';;\n*) echo '{{\"result\":{{\"agent\":{{\"agent_status\":\"working\"}}}}}}';;\nesac\n",
                calls.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let socket = dir.path().join("s.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut request = String::new();
                    let _ = reader.read_line(&mut request);
                    // Only the subscription is served here; any other
                    // connection is hung up on, and its call runs the CLI.
                    if !request.contains("events.subscribe") {
                        return;
                    }
                    let mut stream = stream;
                    let _ = writeln!(stream, "{ACK}");
                    std::thread::sleep(Duration::from_millis(1500));
                    let _ = writeln!(
                        stream,
                        r#"{{"event":"pane_exited","data":{{"pane_id":"w1:p1"}}}}"#
                    );
                    std::thread::sleep(Duration::from_secs(2));
                });
            }
        });
        let mux = HerdrMux::with_bin(&bin).with_environment(&socket, dir.path());
        mux.set_detected_for_test(detected(true));
        let started = Instant::now();
        let outcome = mux
            .wait_in(
                &PaneId::new("w1:p1"),
                &shprd_mux::Waited::Exit,
                Duration::from_secs(10),
            )
            .unwrap();
        assert!(outcome.exited);
        assert!(started.elapsed() < Duration::from_secs(5));
        // Polling every 250 ms for 1.5 s would be about 12 processes (two per
        // look); the stream makes it the first look and the confirming one.
        let forks = std::fs::read_to_string(&calls).unwrap().lines().count();
        assert!(forks <= 6, "{forks} herdr processes for one exit wait");
    }

    #[test]
    fn a_missing_socket_falls_back_to_polling() {
        let dir = tempfile::tempdir().unwrap();
        let fake = fake(&[]);
        let mux = HerdrMux::with_bin(fake.mux.bin())
            .with_environment(dir.path().join("none.sock"), dir.path());
        mux.set_detected_for_test(detected(true));
        let events = mux.poll_events(Duration::from_millis(300)).unwrap();
        assert!(events.is_empty());
        assert!(mux.seen().is_some(), "the poll path took a baseline");
    }

    #[test]
    fn a_snapshot_without_panes_is_an_error() {
        let value: Value = serde_json::from_str(SNAPSHOT).unwrap();
        let error = Snapshot::from_result(&value["id"]).unwrap_err();
        assert!(error.to_string().contains("without a snapshot"));
    }
}
