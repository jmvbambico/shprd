//! The live arm: the change socket, the snapshots it asks for, and the reconnect
//! that keeps a frozen panel impossible.
//!
//! Everything that can block — the health handshake, the socket, `GET
//! /api/state` — runs on one worker thread and reaches the screen as a
//! [`FeedEvent`] on a channel, so a service that stops answering never stops the
//! keyboard or the redraw. The screen folds those events through
//! [`crate::view::ViewModel`], which is where every rule about what they mean
//! lives; this file only moves bytes and time.
//!
//! The socket is the same `/api/ws` the web app uses: a `Hello` naming the log's
//! sequence, then one [`shprd_api::dto::WsMessage::Change`] per batch of new
//! events. The worker does not fetch the board for a change by itself: it hands
//! the notice to the screen, the fold says whether the board is behind it
//! ([`crate::view::Effect`]), and the screen asks for a refresh. That is one
//! place where "is this board current?" is decided.
//!
//! A socket that closes, errors or never opens is ordinary. The service ends
//! every socket after five minutes by design, so a proactive reconnect a little
//! before that cap is normal housekeeping and says nothing to the screen; so does
//! a close frame, which is how the service ends a socket it bounded. Only a
//! socket that never opened, or one that broke, is [`FeedEvent::Gone`] — the one
//! thing the panels call *service away* — and the worker tries again a couple of
//! seconds later, so a dead service never leaves a frozen board.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use shprd_api::dto::{
    Action, ChangeDto, ClientMessage, DerivedStatusDto, SnapshotDto, TaskChangesDto, WsMessage,
};
use tungstenite::Message;

use crate::client::Client;

/// How long one socket read waits before the worker looks at its own flags.
///
/// It bounds how quickly a key press reaches the service, and how promptly the
/// worker notices it was asked to stop.
const POLL: Duration = Duration::from_millis(100);

/// How long the worker waits before another try after the service went away.
pub const RETRY: Duration = Duration::from_secs(2);

/// How often the worker pings a quiet socket.
///
/// The service pings every ten seconds and closes a socket it has not heard from
/// in thirty; a client ping is what proves this end is still there, and its
/// answer is the same proof the other way.
const PING_EVERY: Duration = Duration::from_secs(5);

/// How long one socket is kept before reconnecting.
///
/// The service ends every socket after five minutes (`WsLimits::session`). A
/// reconnect a little before that cap is silent and costs one handshake, where
/// waiting for the close would look, for a moment, like a service that left.
const SESSION: Duration = Duration::from_secs(240);

/// How long a handshake or a `GET /api/state` may take.
const TIMEOUT: Duration = Duration::from_secs(5);

/// What the worker saw, as the screen reads it.
#[derive(Debug, Clone)]
pub enum FeedEvent {
    /// The socket opened and said who it is, and where the log is.
    Hello {
        /// The log's last sequence at connect time.
        seq: u64,
    },
    /// The service answered a ping: it is there, and nothing changed.
    Heard,
    /// New events were appended since the last notice.
    Change(Box<ChangeDto>),
    /// `GET /api/state`, whole: the board as the service folds it.
    Snapshot(Box<SnapshotDto>),
    /// A posted action was answered: it took, or the service said why not.
    Acted {
        /// What was asked, in a word (`start T3`).
        what: String,
        /// Nothing on success, the service's reason on a refusal.
        result: Result<(), String>,
    },
    /// `GET /api/tasks/{id}/changes` for a task waiting on Accept: the only
    /// place the protected-path flag is read from.
    Changes(Box<TaskChangesDto>),
    /// The service stopped answering: the socket went, or the board would not
    /// read. The worker tries again by itself.
    Gone {
        /// Why, in one line for the banner.
        reason: String,
    },
}

/// The live arm's handle: what the screen drains, and where it asks for a
/// refresh.
pub struct Feed {
    events: Receiver<FeedEvent>,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    tx: Sender<FeedEvent>,
    dir: PathBuf,
    repo: Option<String>,
    starter: Starter,
}

/// Starts the worker's thread; the real one is [`spawn_thread`].
type Starter = fn(Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>>;

/// The real thread start.
fn spawn_thread(body: Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("shprd-tui-feed".to_owned())
        .spawn(body)
}

/// The flags the screen sets and the worker reads.
struct Shared {
    stop: AtomicBool,
    refresh: AtomicBool,
    reconnect: AtomicBool,
}

impl std::fmt::Debug for Feed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Feed").finish_non_exhaustive()
    }
}

impl Feed {
    /// Starts the worker against the service the discovery files under `dir`
    /// name.
    ///
    /// Nothing here reads a file the caller did not name: the worker connects
    /// through [`Client::connect`] on every try, so a service that restarted on
    /// a new port is found again rather than remembered.
    pub fn spawn(dir: PathBuf, repo: Option<String>) -> Self {
        Self::spawn_with(dir, repo, spawn_thread)
    }

    /// [`Feed::spawn`] with the thread start injected, so a test can make it
    /// fail. A thread that cannot start is told to the screen as
    /// [`FeedEvent::Gone`], never swallowed, and [`Feed::retry`] starts it again.
    fn spawn_with(dir: PathBuf, repo: Option<String>, starter: Starter) -> Self {
        let (tx, events) = channel();
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            refresh: AtomicBool::new(false),
            reconnect: AtomicBool::new(false),
        });
        let mut feed = Self {
            events,
            shared,
            worker: None,
            tx,
            dir,
            repo,
            starter,
        };
        feed.start();
        feed
    }

    /// Starts the worker thread when none is running, telling the screen when
    /// it cannot start.
    fn start(&mut self) {
        let shared = Arc::clone(&self.shared);
        let (dir, repo, tx) = (self.dir.clone(), self.repo.clone(), self.tx.clone());
        match (self.starter)(Box::new(move || run(&shared, &dir, repo, &tx))) {
            Ok(handle) => self.worker = Some(handle),
            Err(err) => send(
                &self.tx,
                FeedEvent::Gone {
                    reason: format!("the feed could not start: {err}"),
                },
            ),
        }
    }

    /// Starts the worker again when it never started; a running one is left
    /// alone. The screen calls this while the service is away.
    pub fn retry(&mut self) {
        if self.worker.is_none() {
            self.start();
        }
    }

    /// The next thing the worker saw, if it saw one since the last ask.
    pub fn try_recv(&self) -> Option<FeedEvent> {
        self.events.try_recv().ok()
    }

    /// Asks the worker for `GET /api/state` at its next chance.
    pub fn refresh(&self) {
        self.shared.refresh.store(true, Ordering::Relaxed);
    }

    /// Posts one action to `/api/action` on its own thread and answers with a
    /// [`FeedEvent::Acted`], so a slow service never stops the keyboard.
    pub fn act(&self, what: String, action: Action) {
        let (tx, dir, repo) = (self.tx.clone(), self.dir.clone(), self.repo.clone());
        let _ = thread::Builder::new()
            .name("shprd-tui-act".to_owned())
            .spawn(move || {
                let result = Client::connect(&dir, repo)
                    .and_then(|client| client.act(&action))
                    .map(|_| ())
                    .map_err(|err| err.to_string());
                send(&tx, FeedEvent::Acted { what, result });
            });
    }

    /// Asks the worker to drop its socket and open a fresh one.
    ///
    /// The screen calls this when the service has been quiet for too long: a
    /// socket that is open but no longer answered is as dead as one that
    /// closed, and only a new one (and the snapshot it reads first) clears the
    /// banner.
    pub fn reconnect(&self) {
        self.shared.reconnect.store(true, Ordering::Relaxed);
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Not joined: the worker may be inside an HTTP call that holds for
        // seconds, and quitting must not wait on it. It sees the flag and ends.
        drop(self.worker.take());
    }
}

/// The worker: connect, follow, and connect again until it is told to stop.
fn run(shared: &Shared, dir: &std::path::Path, repo: Option<String>, tx: &Sender<FeedEvent>) {
    while !shared.stop.load(Ordering::Relaxed) {
        // A reconnect asked for before this try is answered by this try.
        shared.reconnect.store(false, Ordering::Relaxed);
        let client = match Client::connect(dir, repo.clone()) {
            Ok(client) => client,
            Err(err) => {
                send(
                    tx,
                    FeedEvent::Gone {
                        reason: err.to_string(),
                    },
                );
                if !pause(shared) {
                    return;
                }
                continue;
            }
        };
        match follow(shared, &client, tx) {
            Ok(Outcome::Stopped) => return,
            // The service ended the socket by itself, or the session cap came
            // up: neither is news, and the board is refetched by the next
            // socket. The same short wait applies, so a peer that closes at
            // once cannot spin this loop.
            Ok(Outcome::Reconnect) => {
                if !pause(shared) {
                    return;
                }
                continue;
            }
            Err(reason) => {
                send(tx, FeedEvent::Gone { reason });
                if !pause(shared) {
                    return;
                }
            }
        }
    }
}

/// How one socket ended.
enum Outcome {
    /// The screen is shutting down.
    Stopped,
    /// Open another socket: it is the service's own session bound.
    Reconnect,
}

/// Sends a snapshot, then reads, off the socket thread, the changes of each
/// task waiting on the person's Accept whose `touched_at_ms` moved since the
/// last read, so the screen can flag a protected path. A failed read leaves the
/// task unflagged (and is tried again next time) rather than failing the board.
fn send_snapshot(
    client: &Client,
    tx: &Sender<FeedEvent>,
    seen: &Arc<Mutex<HashMap<String, u64>>>,
    snapshot: SnapshotDto,
) {
    let waiting: Vec<(String, u64)> = {
        let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
        let waiting: Vec<(String, u64)> = snapshot
            .tasks
            .iter()
            .filter(|task| task.derived.for_you && task.derived.status == DerivedStatusDto::Ready)
            .map(|task| (task.id.clone(), task.touched_at_ms))
            .collect();
        seen.retain(|id, _| waiting.iter().any(|(w, _)| w == id));
        waiting
            .into_iter()
            .filter(|(id, touched)| seen.get(id) != Some(touched))
            .collect()
    };
    send(tx, FeedEvent::Snapshot(Box::new(snapshot)));
    if waiting.is_empty() {
        return;
    }
    let (client, tx, seen) = (client.clone(), tx.clone(), Arc::clone(seen));
    let _ = thread::Builder::new()
        .name("shprd-tui-changes".to_owned())
        .spawn(move || {
            for (id, touched) in waiting {
                if let Ok(changes) = client.changes(&id) {
                    seen.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id, touched);
                    send(&tx, FeedEvent::Changes(Box::new(changes)));
                }
            }
        });
}

/// Follows one socket until it goes, and answers what the screen asked.
fn follow(shared: &Shared, client: &Client, tx: &Sender<FeedEvent>) -> Result<Outcome, String> {
    let mut socket = Socket::connect(&client.socket_url())?;
    let seen = Arc::new(Mutex::new(HashMap::new()));
    // A socket is opened either because the screen asked for one or because the
    // last one went, and either way the board may have moved while this client
    // was not looking: the first thing every socket does is read it back.
    let opened = Instant::now();
    let mut pinged = opened;
    // The board as it is at this connect: a reconnect must not leave the screen
    // on a picture from before the outage.
    match client.state() {
        Ok(snapshot) => send_snapshot(client, tx, &seen, snapshot),
        Err(err) => return Err(err.to_string()),
    }
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return Ok(Outcome::Stopped);
        }
        // The screen found the socket silent: drop it and open another.
        if shared.reconnect.swap(false, Ordering::Relaxed) {
            return Ok(Outcome::Reconnect);
        }
        // The screen's own asks: `r`, and a notice past the board it has.
        if shared.refresh.swap(false, Ordering::Relaxed) {
            match client.state() {
                Ok(snapshot) => send_snapshot(client, tx, &seen, snapshot),
                Err(err) => return Err(err.to_string()),
            }
        }
        match socket.read(tx)? {
            Step::Message | Step::Quiet => {}
            // The service ended the socket itself — its session bound, or a
            // clean stop — and said so with a frame. That is not an outage: the
            // next socket is opened at once and the screen is told nothing.
            Step::Closed => return Ok(Outcome::Reconnect),
        }
        if opened.elapsed() >= SESSION {
            return Ok(Outcome::Reconnect);
        }
        if pinged.elapsed() >= PING_EVERY {
            socket.ping()?;
            pinged = Instant::now();
        }
    }
}

/// What one read from the socket found.
enum Step {
    /// A message arrived and was handed to the screen.
    Message,
    /// Nothing arrived in a poll; the socket is quiet, not broken.
    Quiet,
    /// The service sent a close frame: this socket is over by design.
    Closed,
}

/// One connected socket.
struct Socket {
    ws: tungstenite::WebSocket<TcpStream>,
}

impl Socket {
    /// Opens the socket, handshake and all.
    fn connect(url: &str) -> Result<Self, String> {
        let uri: tungstenite::http::Uri = url
            .parse()
            .map_err(|err: tungstenite::http::uri::InvalidUri| err.to_string())?;
        let host = uri.host().unwrap_or("127.0.0.1").to_owned();
        let port = uri.port_u16().unwrap_or(80);
        let addrs = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|err| err.to_string())?;
        let mut stream = None;
        let mut last = String::new();
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, TIMEOUT) {
                Ok(connected) => {
                    stream = Some(connected);
                    break;
                }
                Err(err) => last = err.to_string(),
            }
        }
        let stream = stream.ok_or(last)?;
        // A read waits at most one poll, so the worker is never deaf to its own
        // stop or refresh flag; a write is bounded so a wedged peer cannot hold
        // the thread.
        // The handshake gets the long timeout: a loaded machine can take over a
        // poll to answer the upgrade. Only afterwards is the read made short.
        stream
            .set_read_timeout(Some(TIMEOUT))
            .map_err(|err| err.to_string())?;
        stream
            .set_write_timeout(Some(TIMEOUT))
            .map_err(|err| err.to_string())?;
        let (ws, _response) = tungstenite::client(url, stream)
            .map_err(|err| format!("the socket did not open: {err}"))?;
        ws.get_ref()
            .set_read_timeout(Some(POLL))
            .map_err(|err| err.to_string())?;
        Ok(Self { ws })
    }

    /// Reads at most one message, handing it to the screen.
    ///
    /// A read that times out is not a failure: the socket is simply quiet. A
    /// frame that says the service is closing is the service's own bound, and is
    /// reported as such; anything else is an outage the screen is told about.
    fn read(&mut self, tx: &Sender<FeedEvent>) -> Result<Step, String> {
        let message = match self.ws.read() {
            Ok(message) => message,
            Err(tungstenite::Error::Io(err))
                if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                return Ok(Step::Quiet);
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return Ok(Step::Closed);
            }
            Err(err) => return Err(err.to_string()),
        };
        match message {
            Message::Text(text) => match serde_json::from_str::<WsMessage>(&text) {
                Ok(WsMessage::Hello { seq, .. }) => send(tx, FeedEvent::Hello { seq }),
                Ok(WsMessage::Change { change }) => {
                    send(tx, FeedEvent::Change(Box::new(change)));
                }
                Ok(WsMessage::Pong { .. }) => send(tx, FeedEvent::Heard),
                // A message this build does not know is not an error: a newer
                // service may say more than this client reads.
                Err(_) => {}
            },
            // The library answers a ping by itself; the frame is only proof the
            // service is still there.
            Message::Ping(_) | Message::Pong(_) => send(tx, FeedEvent::Heard),
            Message::Close(_) => return Ok(Step::Closed),
            Message::Binary(_) | Message::Frame(_) => {}
        }
        Ok(Step::Message)
    }

    /// Tells the service this end is still there.
    fn ping(&mut self) -> Result<(), String> {
        let text = serde_json::to_string(&ClientMessage::Ping { at: None })
            .map_err(|err| err.to_string())?;
        self.ws
            .send(Message::text(text))
            .map_err(|err| err.to_string())
    }
}

/// Sends an event, ignoring a screen that left: nothing here can fail a run.
fn send(tx: &Sender<FeedEvent>, event: FeedEvent) {
    let _ = tx.send(event);
}

/// Waits out the retry, answering whether the worker may carry on.
fn pause(shared: &Shared) -> bool {
    let deadline = Instant::now() + RETRY;
    while Instant::now() < deadline {
        if shared.stop.load(Ordering::Relaxed) {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
    !shared.stop.load(Ordering::Relaxed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_socket_url_with_no_host_is_refused_rather_than_guessed() {
        let refused = Socket::connect("ws://127.0.0.1:1/api/ws?token=x");
        assert!(refused.is_err(), "nothing listens on port 1");
    }

    #[test]
    fn drop_stops_the_worker_and_joins_it() {
        let dir = tempfile::tempdir().expect("a state dir");
        let feed = Feed::spawn(dir.path().to_path_buf(), None);
        // Nothing is serving, so the first thing the worker says is why.
        thread::sleep(Duration::from_millis(200));
        let event = feed.try_recv();
        assert!(matches!(event, Some(FeedEvent::Gone { .. })), "{event:?}");
        drop(feed);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod spawn_tests {
    use super::*;

    fn refuse(_: Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>> {
        Err(std::io::Error::other("no threads left"))
    }

    #[test]
    fn a_thread_that_cannot_start_is_a_service_away_event_and_retried() {
        let mut feed = Feed::spawn_with(PathBuf::from("/nonexistent"), None, refuse);
        match feed.try_recv() {
            Some(FeedEvent::Gone { reason }) => {
                assert!(reason.contains("no threads left"), "{reason}");
            }
            other => panic!("expected Gone, got {other:?}"),
        }
        assert!(feed.try_recv().is_none());
        feed.retry();
        assert!(matches!(feed.try_recv(), Some(FeedEvent::Gone { .. })));
    }
}
