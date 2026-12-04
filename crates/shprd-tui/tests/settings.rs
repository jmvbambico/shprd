//! The settings round trip against a fake service on loopback: the panel reads
//! the settings, a person's edit becomes a `PUT`, and the answer redraws the
//! row with the layer it now comes from. A refused write shows the service's
//! own words. Everything it serves is fixture data.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};
use shprd_tui::settings::{SettingsEvent, SettingsState, SettingsWorker};

/// The fake's settings: key, value, layer.
type Rows = Arc<Mutex<Vec<(String, Value, String)>>>;

fn document(rows: &Rows) -> Value {
    let values: Vec<Value> = rows
        .lock()
        .unwrap()
        .iter()
        .map(|(key, value, source)| json!({"key": key, "value": value, "source": source}))
        .collect();
    json!({"repo": "shprd test", "values": values, "problems": []})
}

fn serve(listener: TcpListener, rows: Rows, puts: Arc<Mutex<Vec<Value>>>, stop: Arc<AtomicBool>) {
    listener.set_nonblocking(true).unwrap();
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let (rows, puts) = (Arc::clone(&rows), Arc::clone(&puts));
                thread::spawn(move || {
                    let _ = answer(stream, &rows, &puts);
                });
            }
            Err(_) => thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn answer(
    mut stream: TcpStream,
    rows: &Rows,
    puts: &Arc<Mutex<Vec<Value>>>,
) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 2048];
    let split = loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let length = head
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    while raw.len() < split + length {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    let body = String::from_utf8_lossy(&raw[split..]).into_owned();
    let first = head.lines().next().unwrap_or_default().to_owned();
    let (status, text) = if first.contains("/api/health") {
        (
            "200 OK",
            r#"{"ok":true,"id":"fake-1","version":"0.0.0-test"}"#.to_owned(),
        )
    } else if first.starts_with("GET /api/settings") {
        ("200 OK", document(rows).to_string())
    } else if first.starts_with("PUT /api/settings") {
        let put: Value = serde_json::from_str(&body).unwrap();
        puts.lock().unwrap().push(put.clone());
        let key = put["key"].as_str().unwrap().to_owned();
        if put.get("value") == Some(&json!("sometimes")) {
            (
                "422 Unprocessable Entity",
                r#"{"code":"invalid","message":"tasks.merge must be one of auto, ask, checks"}"#
                    .to_owned(),
            )
        } else {
            let layer = if put["for_repo"] == json!(true) {
                "repo_entry"
            } else {
                "you"
            };
            let rows_ref = rows;
            let mut rows = rows_ref.lock().unwrap();
            let row = rows.iter_mut().find(|r| r.0 == key).unwrap();
            let outcome = if let Some(value) = put.get("value") {
                row.1 = value.clone();
                row.2 = layer.to_owned();
                "stored"
            } else {
                row.2 = "built_in".to_owned();
                "removed"
            };
            drop(rows);
            (
                "200 OK",
                json!({"outcome": outcome, "settings": document(rows_ref)}).to_string(),
            )
        }
    } else {
        (
            "404 Not Found",
            r#"{"code":"not_found","message":"no such route"}"#.to_owned(),
        )
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

/// A fake service in a state directory, with the rows it starts with.
struct Fake {
    rows: Rows,
    puts: Arc<Mutex<Vec<Value>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Fake {
    fn start(state: &std::path::Path) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(
            state.join("service.json"),
            format!(r#"{{"port":{port},"id":"fake-1","pid":1}}"#),
        )
        .unwrap();
        std::fs::write(state.join("token"), "test-token\n").unwrap();
        let rows: Rows = Arc::new(Mutex::new(vec![
            ("roles.worker.agent".into(), json!("claude"), "you".into()),
            ("tasks.merge".into(), json!("ask"), "built_in".into()),
            ("tasks.max_running".into(), json!(4), "built_in".into()),
        ]));
        let puts = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (rows, puts, stop) = (Arc::clone(&rows), Arc::clone(&puts), Arc::clone(&stop));
            thread::spawn(move || serve(listener, rows, puts, stop))
        };
        Self {
            rows,
            puts,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn press(state: &mut SettingsState, worker: &SettingsWorker, code: KeyCode) {
    if let Some(command) = state.key(KeyEvent::new(code, KeyModifiers::NONE)) {
        worker.submit(command).unwrap();
    }
}

/// Folds worker events into the state until `done` holds.
fn wait(state: &mut SettingsState, worker: &SettingsWorker, done: impl Fn(&SettingsState) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        while let Some(event) = worker.try_recv() {
            state.apply(event);
        }
        if done(state) {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out; error: {:?}", state.error);
}

#[test]
fn an_edit_round_trips_through_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(dir.path());
    let worker = SettingsWorker::spawn(dir.path().to_path_buf(), None).unwrap();
    let mut state = SettingsState::default();
    worker.submit(state.due().unwrap()).unwrap();
    wait(&mut state, &worker, |s| s.doc.is_some());
    assert_eq!(state.doc.as_ref().unwrap().values.len(), 3);

    // Row 2 is tasks.max_running: write it for the repository.
    press(&mut state, &worker, KeyCode::Down);
    press(&mut state, &worker, KeyCode::Down);
    press(&mut state, &worker, KeyCode::Char('s'));
    press(&mut state, &worker, KeyCode::Enter);
    press(&mut state, &worker, KeyCode::Char('2'));
    press(&mut state, &worker, KeyCode::Enter);
    wait(&mut state, &worker, |s| s.notice.is_some());
    assert_eq!(
        fake.puts.lock().unwrap().last().unwrap(),
        &json!({"key": "tasks.max_running", "value": 2, "for_repo": true})
    );
    let row = &state.doc.as_ref().unwrap().values[2];
    assert_eq!(row.value, Some(json!(2)));
    assert_eq!(shprd_tui::settings::source_name(row.source), "repo_entry");
    assert_eq!(state.notice.as_deref(), Some("tasks.max_running: stored"));

    // Remove it again: the key inherits, after a second press confirms.
    press(&mut state, &worker, KeyCode::Char('d'));
    // A repeat inside 300 ms is not the second press.
    press(&mut state, &worker, KeyCode::Char('d'));
    assert!(state.notice.as_deref().is_some_and(|n| n.contains("again")));
    std::thread::sleep(std::time::Duration::from_millis(350));
    press(&mut state, &worker, KeyCode::Char('d'));
    wait(&mut state, &worker, |s| {
        s.notice.as_deref() == Some("tasks.max_running: removed, it inherits again")
    });
    assert_eq!(
        shprd_tui::settings::source_name(state.doc.as_ref().unwrap().values[2].source),
        "built_in"
    );
    assert_eq!(fake.rows.lock().unwrap()[2].2, "built_in");
}

#[test]
fn a_refused_write_comes_back_in_the_services_words() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = Fake::start(dir.path());
    let worker = SettingsWorker::spawn(dir.path().to_path_buf(), None).unwrap();
    let mut state = SettingsState::default();
    worker.submit(state.due().unwrap()).unwrap();
    wait(&mut state, &worker, |s| s.doc.is_some());
    press(&mut state, &worker, KeyCode::Down);
    press(&mut state, &worker, KeyCode::Enter);
    for c in "sometimes".chars() {
        press(&mut state, &worker, KeyCode::Char(c));
    }
    press(&mut state, &worker, KeyCode::Enter);
    wait(&mut state, &worker, |s| s.error.is_some());
    let error = state.error.clone().unwrap();
    assert!(
        error.contains("tasks.merge must be one of auto, ask, checks"),
        "{error}"
    );
    assert_eq!(
        state.doc.as_ref().unwrap().values[1].value,
        Some(json!("ask"))
    );
}

#[test]
fn no_service_is_an_error_line_not_a_hang() {
    let dir = tempfile::tempdir().unwrap();
    let worker = SettingsWorker::spawn(dir.path().to_path_buf(), None).unwrap();
    let mut state = SettingsState::default();
    worker.submit(state.due().unwrap()).unwrap();
    wait(&mut state, &worker, |s| s.error.is_some());
    assert!(
        state
            .error
            .clone()
            .unwrap()
            .contains("no shprd service is running")
    );
    let _ = SettingsEvent::Failed {
        what: String::new(),
        reason: String::new(),
    };
}
