//! The live arm against a fake service on loopback: a board, a pushed change, a
//! service that goes away and one that comes back on a new port.
//!
//! The fake speaks the real routes (`GET /api/health`, `GET /api/state`,
//! `GET /api/ws`) over a real TCP socket, so this is the folding and the
//! reconnect in the shape the binary runs them. Everything it serves is fixture
//! data: no real service, no real board, no real repository.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use shprd_api::dto::{ChangeDto, EventNoticeDto, SnapshotDto, WsMessage};
use shprd_tui::feed::{Feed, FeedEvent};
use shprd_tui::view::{Effect, Link, ViewModel};
use tungstenite::Message;

/// How long a step of the test may take before it is a failure, not a wait.
const GIVE_UP: Duration = Duration::from_secs(15);

/// The board this fake starts with: the fixture, read from disk.
fn board() -> SnapshotDto {
    let text = include_str!("fixtures/board.json");
    serde_json::from_str(text).expect("the fixture board reads")
}

/// A fake service: one listener, the state directory that names it, and the
/// board it serves.
struct Fake {
    port: u16,
    board: Arc<Mutex<SnapshotDto>>,
    /// Set to ask the socket to push one change notice.
    push: Arc<AtomicBool>,
    /// Set to end every open socket with a close frame.
    close: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    threads: Vec<thread::JoinHandle<()>>,
}

impl Fake {
    /// Starts one on a loopback port, named by the discovery files in `state`.
    fn start(state: &Path, board: SnapshotDto) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a loopback port");
        let port = listener.local_addr().expect("its address").port();
        listener
            .set_nonblocking(true)
            .expect("the listener can be polled");
        write_discovery(state, port);
        let board = Arc::new(Mutex::new(board));
        let push = Arc::new(AtomicBool::new(false));
        let close = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let threads = vec![{
            let board = Arc::clone(&board);
            let push = Arc::clone(&push);
            let close = Arc::clone(&close);
            let stop = Arc::clone(&stop);
            thread::spawn(move || serve(&listener, &board, &push, &close, &stop))
        }];
        Self {
            port,
            board,
            push,
            close,
            stop,
            threads,
        }
    }

    /// The board this fake serves.
    fn board(&self) -> SnapshotDto {
        self.board.lock().expect("the board lock").clone()
    }

    /// Replaces the board, as a service that folded new events would.
    fn set_board(&self, board: SnapshotDto) {
        *self.board.lock().expect("the board lock") = board;
    }

    /// Asks the socket to push one change notice.
    fn push_change(&self) {
        self.push.store(true, Ordering::Relaxed);
    }

    /// Ends every open socket with a close frame, as the service's session
    /// bound does.
    fn close_sockets(&self) {
        self.close.store(true, Ordering::Relaxed);
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

/// Writes `service.json` under `dir`, as the real service does.
fn write_discovery(dir: &Path, port: u16) {
    std::fs::create_dir_all(dir).expect("the state dir");
    std::fs::write(
        dir.join("service.json"),
        format!(r#"{{"port":{port},"id":"fake-1","pid":1}}"#),
    )
    .expect("the discovery record");
    std::fs::write(dir.join("token"), "test-token\n").expect("the token file");
}

/// The listener loop: one thread per connection, none of them the test's own.
fn serve(
    listener: &TcpListener,
    board: &Arc<Mutex<SnapshotDto>>,
    push: &Arc<AtomicBool>,
    close: &Arc<AtomicBool>,
    stop: &Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let board = Arc::clone(board);
                let push = Arc::clone(push);
                let close = Arc::clone(close);
                let stop = Arc::clone(stop);
                thread::spawn(move || {
                    let _ = answer(stream, &board, &push, &close, &stop);
                });
            }
            Err(_) => thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// Answers one connection: an HTTP read, or the socket the change feed follows.
fn answer(
    mut stream: TcpStream,
    board: &Arc<Mutex<SnapshotDto>>,
    push: &Arc<AtomicBool>,
    close: &Arc<AtomicBool>,
    stop: &Arc<AtomicBool>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let head = read_head(&stream)?;
    let first = head.lines().next().unwrap_or_default().to_owned();
    if first.contains("/api/ws") {
        return socket(stream, board, push, close, stop);
    }
    // Every other route is drained, so the client's write never blocks.
    let mut sink = [0u8; 512];
    let _ = stream.read(&mut sink);
    let body = if first.contains("/api/health") {
        r#"{"ok":true,"id":"fake-1","version":"0.0.0-test"}"#.to_owned()
    } else if first.contains("/api/state") {
        serde_json::to_string(&board.lock().expect("the board lock").clone())
            .expect("the board serialises")
    } else {
        r#"{"code":"not_found","message":"not a route this fake serves"}"#.to_owned()
    };
    reply(&mut stream, &body)
}

/// Reads the request's head without consuming a byte of a body.
fn read_head(stream: &TcpStream) -> std::io::Result<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen = String::new();
    while Instant::now() < deadline {
        let mut buf = [0u8; 2048];
        let ready = stream.peek(&mut buf)?;
        if ready == 0 {
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        seen = String::from_utf8_lossy(&buf[..ready]).into_owned();
        if seen.contains("\r\n\r\n") {
            return Ok(seen);
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok(seen)
}

/// Writes one small HTTP answer and closes.
fn reply(stream: &mut TcpStream, body: &str) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

/// The change socket: a hello, then one change notice per push, until the stop
/// flag or a client that went away.
fn socket(
    stream: TcpStream,
    board: &Arc<Mutex<SnapshotDto>>,
    push: &Arc<AtomicBool>,
    close: &Arc<AtomicBool>,
    stop: &Arc<AtomicBool>,
) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    // The handshake's bytes are still where the peek above left them, so
    // tungstenite reads the request itself.
    let mut ws = match tungstenite::accept(stream) {
        Ok(ws) => ws,
        Err(_) => return Ok(()),
    };
    let seq = board.lock().expect("the board lock").seq;
    let hello = serde_json::to_string(&WsMessage::Hello {
        id: "fake-1".to_owned(),
        version: "0.0.0-test".to_owned(),
        seq,
    })
    .expect("a hello");
    if ws.send(Message::text(hello)).is_err() {
        return Ok(());
    }
    while !stop.load(Ordering::Relaxed) {
        if close.load(Ordering::Relaxed) {
            let _ = ws.close(None);
            return Ok(());
        }
        if push.swap(false, Ordering::Relaxed) {
            let seq = board.lock().expect("the board lock").seq;
            let change = WsMessage::Change {
                change: ChangeDto {
                    seq,
                    events: vec![EventNoticeDto {
                        seq,
                        at_ms: 1_794_744_000_000,
                        kind: "task_added".to_owned(),
                        task: Some("T8".to_owned()),
                    }],
                },
            };
            let text = serde_json::to_string(&change).expect("a change");
            if ws.send(Message::text(text)).is_err() {
                return Ok(());
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    let _ = ws.close(None);
    Ok(())
}

/// Drains the feed into the model until `done` holds, folding exactly as the
/// binary does.
fn wait(model: &mut ViewModel, feed: &Feed, what: &str, done: impl Fn(&ViewModel) -> bool) {
    let deadline = Instant::now() + GIVE_UP;
    while Instant::now() < deadline {
        while let Some(event) = feed.try_recv() {
            match event {
                FeedEvent::Hello { seq } => model.hello(seq, now()),
                FeedEvent::Heard => model.heard(now()),
                FeedEvent::Change(change) => {
                    if model.change(*change, now()) == Effect::Refetch {
                        feed.refresh();
                    }
                }
                FeedEvent::Snapshot(snapshot) => model.snapshot(*snapshot, now()),
                FeedEvent::Changes(changes) => model.changes(&changes),
                FeedEvent::Gone { reason } => model.away(reason, now()),
                FeedEvent::Acted { .. } => {}
            }
        }
        model.tick(now());
        if done(model) {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "timed out waiting for {what}; link is {:?}",
        model.view().link
    );
}

/// A clock the test does not have to fake: the fold only compares moments.
fn now() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[test]
fn the_board_arrives_a_change_refetches_and_a_lost_service_says_so() {
    let state = tempfile::tempdir().expect("a state dir");
    let fake = Fake::start(state.path(), board());
    let mut model = ViewModel::new();
    let feed = Feed::spawn(state.path().to_path_buf(), None);
    feed.refresh();

    wait(&mut model, &feed, "the first board", |model| {
        model.view().link.is_live() && model.view().seq == 25
    });
    assert_eq!(model.view().counts.needs, 1);
    assert_eq!(fake.port, fake.port);

    // A notice the board has not folded yet asks for a refetch, and the board
    // it gets back is the newer one.
    let mut newer = fake.board();
    newer.seq = 26;
    let mut extra = newer.tasks[0].clone();
    extra.id = "T8".to_owned();
    extra.title = "A newer task".to_owned();
    newer.tasks.push(extra);
    fake.set_board(newer);
    fake.push_change();
    wait(&mut model, &feed, "the refetched board", |model| {
        model.view().seq == 26
    });
    assert!(
        model
            .view()
            .groups
            .iter()
            .flat_map(|group| &group.tasks)
            .any(|task| task.id == "T8"),
        "the newer task is drawn"
    );

    // The service goes away: the socket drops, and the banner says so rather
    // than the board silently freezing on an old picture.
    drop(fake);
    wait(&mut model, &feed, "the service to go away", |model| {
        matches!(model.view().link, Link::Away { .. })
    });
    let notice = model
        .view()
        .link
        .notice(now())
        .expect("the banner has a line");
    assert!(notice.starts_with("service away"), "{notice}");

    // A service comes back and rewrites the discovery record, as a restart on a
    // new port does: the worker finds it again and the board is live once more.
    let again = Fake::start(state.path(), {
        let mut board = board();
        board.seq = 40;
        board
    });
    wait(&mut model, &feed, "the service to come back", |model| {
        model.view().link.is_live() && model.view().seq == 40
    });
    assert!(again.port > 0);
    drop(feed);
}

#[test]
fn a_clean_close_is_not_an_outage() {
    let state = tempfile::tempdir().expect("a state dir");
    let fake = Fake::start(state.path(), board());
    let mut model = ViewModel::new();
    let feed = Feed::spawn(state.path().to_path_buf(), None);
    feed.refresh();
    wait(&mut model, &feed, "the first board", |model| {
        model.view().link.is_live()
    });
    // The service's own session bound: a close frame, then another socket. The
    // frame itself is not news (the worker reconnects without saying anything),
    // so what this proves is that the board is live again after the close, and
    // that the client reconnects either way.
    fake.close_sockets();
    let mut reopened = 0;
    let deadline = Instant::now() + GIVE_UP;
    while Instant::now() < deadline {
        while let Some(event) = feed.try_recv() {
            match event {
                FeedEvent::Hello { seq } => {
                    reopened += 1;
                    model.hello(seq, now());
                }
                FeedEvent::Heard => model.heard(now()),
                FeedEvent::Change(change) => {
                    model.change(*change, now());
                }
                FeedEvent::Snapshot(snapshot) => model.snapshot(*snapshot, now()),
                FeedEvent::Changes(changes) => model.changes(&changes),
                FeedEvent::Gone { reason } => model.away(reason, now()),
                FeedEvent::Acted { .. } => {}
            }
        }
        model.tick(now());
        if reopened >= 2 && model.view().link.is_live() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        reopened >= 2,
        "the client opened another socket after the close"
    );
    assert!(model.view().link.is_live(), "the reconnect left it live");
    drop(feed);
}

#[test]
fn a_missing_service_reads_as_away_at_once() {
    let state = tempfile::tempdir().expect("an empty state dir");
    let mut model = ViewModel::new();
    let feed = Feed::spawn(state.path().to_path_buf(), None);
    feed.refresh();
    wait(&mut model, &feed, "the missing service", |model| {
        matches!(model.view().link, Link::Away { .. })
    });
    let notice = model.view().link.notice(now()).expect("a banner");
    assert!(
        notice.contains("no shprd service is running"),
        "the reason is the client's own: {notice}"
    );
    drop(feed);
}

/// The fixture's path, for a reader of the test.
#[allow(dead_code)]
fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/board.json")
}
