//! The terminal socket: a pane's screen pushed to a page, and keys typed back.
//!
//! `GET /api/terminal?space=&pane=` upgrades to a WebSocket attached to **one**
//! pane, chosen by the query and checked before the upgrade. A socket is born
//! attached and stays attached to that pane, which is the whole of "one attach
//! per socket": there is no message that re-aims it.
//!
//! What it does, and what it deliberately does not:
//!
//! - **Watch by default.** The service reads the pane's screen through the host
//!   ([`TerminalHost::read`]) and pushes it whole whenever it changes. It never
//!   resizes the pane — the agent's own window is the reference, and a page of a
//!   different size must not reflow it.
//! - **Type on demand.** Input is closed until the page sends `input_open` (once,
//!   on the first key the person presses). Before that, `input` and `key` are
//!   refused with a notice.
//! - **No pane but the one the service resolves.** `space` is `coordinator` or a
//!   task id, and the host resolves it exactly as a chat line is routed
//!   ([`TerminalHost::resolve`]); a `pane` in the query must equal the resolved
//!   one, so a client cannot name a pane of its own choosing.
//! - **Bounded everywhere.** At most [`MAX_SOCKETS`] terminals are open at once
//!   (`1013`), a socket sends at most [`INPUT_BURST`] messages in
//!   [`INPUT_WINDOW`] (`1013`), a message is at most [`MAX_INPUT`] bytes, a
//!   screen is at most [`MAX_SCREEN`] bytes (the start is cut, and the page is
//!   told), a slow reader's send is abandoned after [`SEND_TIMEOUT`] (`1013`),
//!   and the socket obeys the same ping, idle and session limits as `/api/ws`
//!   ([`WsLimits`]).
//! - **The gate.** The route is behind the same gate as every other, so a socket
//!   upgrade needs a credential **and** this service's own `Origin`. A bearer
//!   token in the query string is accepted on `/api/ws` only, never here: no
//!   session token appears in a URL.
//!
//! Nothing typed is ever logged, and nothing is replayed: input that did not
//! reach the pane is the person's to retype, which the page says.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::api::AppState;
use crate::dto::ErrorCode;
use crate::dto::{TerminalClientMsg, TerminalServerMsg};
use crate::error::ApiReject;

/// How many terminal sockets may be open at once.
pub const MAX_SOCKETS: usize = 8;

/// How many client messages one socket may send in [`INPUT_WINDOW`].
pub const INPUT_BURST: usize = 200;

/// The window [`INPUT_BURST`] is counted in.
pub const INPUT_WINDOW: Duration = Duration::from_secs(10);

/// The most text one `input` message may carry, in bytes.
pub const MAX_INPUT: usize = 16 * 1024;

/// The most one screen may weigh, in bytes: a screen past it loses its start.
pub const MAX_SCREEN: usize = 1024 * 1024;

/// How long a send to a slow page may take before the socket is dropped.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// How many lines of the pane one read asks for.
pub const READ_LINES: usize = 5000;

/// How often the pane is looked at while its screen moves.
const POLL: Duration = Duration::from_millis(400);

/// How many unchanged looks in a row keep the fast pace before it slows down.
const STILL_FAST: u32 = 5;

/// The slowest a pane whose screen stands still is looked at.
///
/// Each socket used to ask the multiplexer every [`POLL`] whether or not the
/// screen had changed: up to 20 blocking reads a second with eight sockets open
/// (audit S22). A screen that has not moved for two seconds is now looked at
/// less and less often, down to this; a key or text from the page, or a screen
/// that moved, brings the fast pace back at once.
const POLL_IDLE: Duration = Duration::from_secs(2);

/// How long one read of a pane serves every socket that watches it.
///
/// Two pages on the same pane (a phone and a laptop) share one read instead of
/// each asking for their own.
const SHARE: Duration = POLL;

/// When to look again after `still` unchanged looks in a row.
fn poll_after(still: u32) -> Duration {
    if still < STILL_FAST {
        return POLL;
    }
    let doublings = (still - STILL_FAST + 1).min(8);
    POLL.saturating_mul(1 << doublings).min(POLL_IDLE)
}

/// A key the page may press, parsed from the word it sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermKey {
    /// Return.
    Enter,
    /// Escape.
    Esc,
    /// Tab.
    Tab,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Backspace.
    Backspace,
    /// Delete.
    Delete,
    /// Home.
    Home,
    /// End.
    End,
    /// Ctrl-C.
    CtrlC,
    /// The space bar, which ticks a row of a pick-several dialog. Only an
    /// answer presses it; no word names it.
    Space,
}

impl TermKey {
    /// The key a word names, or `None` for a word that is not on the list.
    pub fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "enter" => Self::Enter,
            "esc" => Self::Esc,
            "tab" => Self::Tab,
            "up" => Self::Up,
            "down" => Self::Down,
            "left" => Self::Left,
            "right" => Self::Right,
            "pageup" => Self::PageUp,
            "pagedown" => Self::PageDown,
            "backspace" => Self::Backspace,
            "delete" => Self::Delete,
            "home" => Self::Home,
            "end" => Self::End,
            "ctrl+c" => Self::CtrlC,
            _ => return None,
        })
    }
}

/// What the terminal socket needs from the multiplexer.
///
/// A trait rather than the host itself for the reason [`crate::ChatWriter`] is:
/// a test drives the socket with a fake pane and no terminal, and the binary
/// wires the host it already drives. Every method is blocking (a host call is a
/// process or a socket round trip), so the socket runs them off the runtime.
pub trait TerminalHost: Send + Sync {
    /// The pane `space` (`coordinator`, a task id, or `agent:<id>` for a headless
    /// agent the service listed) runs its agent in.
    ///
    /// `pane`, when the client named one, must be that pane: `Err` otherwise.
    /// `Err` is also a space with no pane open. The message is shown to the
    /// person as the reason, so it says what to do.
    fn resolve(&self, space: &str, pane: Option<&str>) -> Result<String, String>;

    /// The last `lines` lines of `pane`'s screen.
    fn read(&self, pane: &str, lines: usize) -> Result<String, String>;

    /// Type `text` into `pane` without pressing enter.
    fn write(&self, pane: &str, text: &str) -> Result<(), String>;

    /// Press `keys` in `pane`, in order.
    fn keys(&self, pane: &str, keys: &[TermKey]) -> Result<(), String>;
}

/// One pane's last read: when, and what it answered.
type Screen = (Instant, Result<String, String>);

/// The host a service holds, with a `Debug` that never prints one, and the count
/// of terminals open right now.
#[derive(Clone, Default)]
pub struct TerminalPort {
    host: Option<Arc<dyn TerminalHost>>,
    open: Arc<AtomicUsize>,
    /// The last read of each watched pane, shared by every socket on it ([`SHARE`]).
    screens: Arc<Mutex<HashMap<String, Screen>>>,
}

impl TerminalPort {
    /// A port with no host: a terminal is refused rather than pretended.
    pub fn new() -> Self {
        Self::default()
    }

    /// The port that watches and types through `host`.
    pub fn with(host: Arc<dyn TerminalHost>) -> Self {
        Self {
            host: Some(host),
            ..Self::default()
        }
    }

    /// The host, when one is wired.
    pub fn get(&self) -> Option<&Arc<dyn TerminalHost>> {
        self.host.as_ref()
    }

    /// `pane`'s screen, from a read another socket made less than [`SHARE`] ago
    /// or from `host` now. Blocking: call it off the runtime.
    fn read_shared(&self, host: &dyn TerminalHost, pane: &str) -> Result<String, String> {
        if let Ok(screens) = self.screens.lock()
            && let Some((at, screen)) = screens.get(pane)
            && at.elapsed() < SHARE
        {
            return screen.clone();
        }
        let screen = host.read(pane, READ_LINES);
        if let Ok(mut screens) = self.screens.lock() {
            // A pane nobody has looked at for a while is forgotten.
            screens.retain(|_, (at, _)| at.elapsed() < POLL_IDLE * 5);
            screens.insert(pane.to_owned(), (Instant::now(), screen.clone()));
        }
        screen
    }
}

impl std::fmt::Debug for TerminalPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalPort")
            .field("wired", &self.host.is_some())
            .field("open", &self.open.load(Ordering::Relaxed))
            .finish()
    }
}

/// Holds one of the [`MAX_SOCKETS`] places, and gives it back on drop.
struct Place(Arc<AtomicUsize>);

impl Place {
    /// Takes a place, or `None` when all of them are taken.
    fn take(open: &Arc<AtomicUsize>) -> Option<Self> {
        let mut now = open.load(Ordering::Acquire);
        loop {
            if now >= MAX_SOCKETS {
                return None;
            }
            match open.compare_exchange(now, now + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Self(open.clone())),
                Err(actual) => now = actual,
            }
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The query: which space, and optionally which of its panes.
#[derive(Debug, Deserialize)]
pub(crate) struct TerminalQuery {
    /// `coordinator` or a task id.
    space: Option<String>,
    /// The pane the client expects; checked, never trusted.
    pane: Option<String>,
}

/// `GET /api/terminal`: attach a socket to one pane.
///
/// Everything that can be refused is refused here, before the upgrade, as a typed
/// body: no host, a full house, a space with no pane.
pub(crate) async fn socket(
    State(state): State<AppState>,
    axum::Extension(door): axum::Extension<shprd_remote::Door>,
    Query(query): Query<TerminalQuery>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(rejection) => {
            return ApiReject::new(
                rejection.status(),
                ErrorCode::BadRequest,
                format!(
                    "{}: this route is a WebSocket and stays open",
                    rejection.body_text()
                ),
            )
            .into_response();
        }
    };
    let Some(host) = state.terminal.get().cloned() else {
        return ApiReject::refused(
            "this service cannot reach a terminal: restart `shprd serve` from a build with the \
             host wired",
        )
        .into_response();
    };
    let Some(place) = Place::take(&state.terminal.open) else {
        return ApiReject::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Refused,
            format!("{MAX_SOCKETS} terminals are open already: close one and try again"),
        )
        .into_response();
    };
    let space = query
        .space
        .as_deref()
        .map(str::trim)
        .filter(|space| !space.is_empty())
        .unwrap_or(crate::chat::COORDINATOR)
        .to_owned();
    let wanted = query.pane;
    let resolved = {
        let host = host.clone();
        let space = space.clone();
        tokio::task::spawn_blocking(move || host.resolve(&space, wanted.as_deref())).await
    };
    let pane = match resolved {
        Ok(Ok(pane)) => pane,
        Ok(Err(reason)) => return ApiReject::refused(reason).into_response(),
        Err(err) => {
            return ApiReject::internal(format!("the pane lookup did not finish: {err}"))
                .into_response();
        }
    };
    upgrade
        .max_message_size(MAX_INPUT + 1024)
        .on_upgrade(move |socket| pump(socket, state, host, space, pane, place, door))
}

/// What a message did to the socket's life.
enum Next {
    Go,
    Close(u16, &'static str),
}

/// Watches one pane until the page goes away or a bound is reached.
async fn pump(
    mut socket: WebSocket,
    state: AppState,
    host: Arc<dyn TerminalHost>,
    space: String,
    pane: String,
    _place: Place,
    door: shprd_remote::Door,
) {
    let limits = state.ws;
    let hello = TerminalServerMsg::Hello {
        space,
        pane: pane.clone(),
    };
    if send(&mut socket, &hello).await.is_err() {
        return;
    }
    let opened = Instant::now();
    let mut heard = opened;
    let mut ping_at = opened + limits.ping;
    let mut poll_at = opened;
    let mut input_open = false;
    let mut seq: u64 = 0;
    let mut still: u32 = 0;
    // What the page has: the last screen shown, as sent (cut to the cap).
    let mut last: Option<String> = None;
    let mut times: VecDeque<Instant> = VecDeque::new();
    loop {
        let wait = poll_at.saturating_duration_since(Instant::now());
        tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    heard = Instant::now();
                    if rate_exceeded(&mut times, heard) {
                        close(&mut socket, 1013, "too many messages; slow down and reconnect").await;
                        return;
                    }
                    match client_message(&mut socket, &host, &pane, &mut input_open, &text, &state, &door).await {
                        Next::Go => {
                            // The page lost track: its next screen is a whole one.
                            if matches!(
                                serde_json::from_str::<TerminalClientMsg>(&text),
                                Ok(TerminalClientMsg::Resync)
                            ) {
                                last = None;
                                still = 0;
                                poll_at = Instant::now();
                            }
                            // Something was typed: its echo is worth seeing soon.
                            if matches!(
                                serde_json::from_str::<TerminalClientMsg>(&text),
                                Ok(TerminalClientMsg::Input { .. } | TerminalClientMsg::Key { .. })
                            ) {
                                still = 0;
                                poll_at = poll_at.min(Instant::now() + POLL);
                            }
                        }
                        Next::Close(code, reason) => {
                            close(&mut socket, code, reason).await;
                            return;
                        }
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => heard = Instant::now(),
                // A binary frame is not part of the protocol.
                Some(Ok(Message::Binary(_))) => {
                    close(&mut socket, 1003, "text messages only").await;
                    return;
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
            },
            _ = tokio::time::sleep(wait) => {}
        }

        let now = Instant::now();
        if now.duration_since(opened) >= limits.session {
            close(
                &mut socket,
                1001,
                "the session limit was reached; reconnect",
            )
            .await;
            return;
        }
        if now.duration_since(heard) >= limits.idle {
            close(
                &mut socket,
                1001,
                "idle; reconnect when there is something to see",
            )
            .await;
            return;
        }
        if now >= ping_at {
            if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                return;
            }
            ping_at = now + limits.ping;
        }
        if now < poll_at {
            continue;
        }
        poll_at = now + poll_after(still);
        let read = {
            let host = host.clone();
            let pane = pane.clone();
            let port = state.terminal.clone();
            tokio::task::spawn_blocking(move || port.read_shared(host.as_ref(), &pane)).await
        };
        let text = match read {
            Ok(Ok(text)) => text,
            Ok(Err(reason)) => {
                let _ = send(&mut socket, &TerminalServerMsg::Ended { reason }).await;
                close(&mut socket, 1001, "the pane is gone").await;
                return;
            }
            Err(_) => return,
        };
        let (shown, cut) = cap_screen(&text);
        if last.as_deref() == Some(shown) {
            still = still.saturating_add(1);
            poll_at = now + poll_after(still);
            continue;
        }
        if still > 0 {
            still = 0;
            poll_at = now + POLL;
        }
        let base = seq;
        seq += 1;
        // The first screen (and the one after a `resync`) is whole; later ones
        // carry only what changed when that is clearly smaller.
        let message = match last.as_deref().and_then(|before| line_delta(before, shown)) {
            Some(delta) if !cut => TerminalServerMsg::Delta {
                text: delta.tail,
                seq,
                base,
                drop: delta.drop,
                keep: delta.keep,
            },
            _ => TerminalServerMsg::Screen {
                text: shown.to_owned(),
                seq,
                cut,
            },
        };
        match tokio::time::timeout(SEND_TIMEOUT, send(&mut socket, &message)).await {
            Ok(Ok(())) => {}
            Ok(Err(())) => return,
            Err(_) => {
                close(&mut socket, 1013, "the page is not keeping up; reconnect").await;
                return;
            }
        }
        last = Some(shown.to_owned());
    }
}

/// What changed between two screens, as a line edit.
#[derive(Debug, PartialEq, Eq)]
struct LineDelta {
    /// Lines that scrolled off the top of the old screen.
    drop: u32,
    /// Lines after those that are the same in both.
    keep: u32,
    /// The rest of the new screen, lines joined by `\n`.
    tail: String,
}

/// The edit that turns `before` into `after`, or `None` when it would not be
/// clearly smaller than sending `after` whole (or there is nothing in common).
///
/// It finds how far the old screen scrolled (`drop`) so that the longest run of
/// its lines still matches the start of the new one (`keep`); the rest is the
/// tail: the visible screen as it is now plus whatever scrolled in.
fn line_delta(before: &str, after: &str) -> Option<LineDelta> {
    let old: Vec<&str> = before.split('\n').collect();
    let new: Vec<&str> = after.split('\n').collect();
    let first = new[0];
    let mut best: Option<(usize, usize)> = None;
    for (at, line) in old.iter().enumerate() {
        if *line != first {
            continue;
        }
        let limit = (old.len() - at).min(new.len());
        let run = old[at..at + limit]
            .iter()
            .zip(&new)
            .take_while(|(a, b)| a == b)
            .count();
        if best.is_none_or(|(_, most)| run > most) {
            best = Some((at, run));
        }
        if run + 1 >= new.len() {
            break;
        }
    }
    let (drop, keep) = best?;
    // A tail needs at least one line, or the page cannot tell where it is.
    if keep >= new.len() {
        return None;
    }
    let tail = new[keep..].join("\n");
    if tail.len().saturating_mul(2) >= after.len() {
        return None;
    }
    Some(LineDelta {
        drop: u32::try_from(drop).ok()?,
        keep: u32::try_from(keep).ok()?,
        tail,
    })
}

/// Counts one more client message; `true` when the window is over its budget.
fn rate_exceeded(times: &mut VecDeque<Instant>, now: Instant) -> bool {
    while let Some(first) = times.front() {
        if now.duration_since(*first) > INPUT_WINDOW {
            times.pop_front();
        } else {
            break;
        }
    }
    times.push_back(now);
    times.len() > INPUT_BURST
}

/// `text` cut to [`MAX_SCREEN`] bytes from its start, on a character boundary.
fn cap_screen(text: &str) -> (&str, bool) {
    if text.len() <= MAX_SCREEN {
        return (text, false);
    }
    let mut from = text.len() - MAX_SCREEN;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    (&text[from..], true)
}

/// Handles one text message from the page.
async fn client_message(
    socket: &mut WebSocket,
    host: &Arc<dyn TerminalHost>,
    pane: &str,
    input_open: &mut bool,
    text: &str,
    state: &AppState,
    door: &shprd_remote::Door,
) -> Next {
    let Ok(message) = serde_json::from_str::<TerminalClientMsg>(text) else {
        return notice(socket, "that message is not part of the terminal protocol").await;
    };
    match message {
        TerminalClientMsg::Ping => {
            let _ = send(socket, &TerminalServerMsg::Pong).await;
            Next::Go
        }
        // Handled by the pump, which owns what was last sent.
        TerminalClientMsg::Resync => Next::Go,
        TerminalClientMsg::InputOpen => {
            // Typing into an agent's terminal is shell-equivalent: a session
            // needs a password entered in the last five minutes, like a drop.
            if state.remote.require_fresh(door).is_err() {
                return notice(
                    socket,
                    "typing needs a password entered in the last five minutes: sign in again",
                )
                .await;
            }
            *input_open = true;
            let _ = send(socket, &TerminalServerMsg::InputReady).await;
            Next::Go
        }
        TerminalClientMsg::Input { data } => {
            if !*input_open {
                return notice(socket, "input is not open: nothing was typed").await;
            }
            if data.is_empty() {
                return Next::Go;
            }
            if data.len() > MAX_INPUT {
                return notice(
                    socket,
                    "that is too much to type at once: nothing was typed",
                )
                .await;
            }
            let host = host.clone();
            let pane = pane.to_owned();
            let done = tokio::task::spawn_blocking(move || host.write(&pane, &data)).await;
            reported(socket, done).await
        }
        TerminalClientMsg::Key { key } => {
            if !*input_open {
                return notice(socket, "input is not open: nothing was typed").await;
            }
            let Some(key) = TermKey::parse(&key) else {
                return notice(socket, "that key is not one a terminal may press").await;
            };
            let host = host.clone();
            let pane = pane.to_owned();
            let done = tokio::task::spawn_blocking(move || host.keys(&pane, &[key])).await;
            reported(socket, done).await
        }
    }
}

/// Tells the page why a write failed, without echoing what was typed.
async fn reported(
    socket: &mut WebSocket,
    done: Result<Result<(), String>, tokio::task::JoinError>,
) -> Next {
    match done {
        Ok(Ok(())) => Next::Go,
        Ok(Err(reason)) => notice(socket, &format!("{reason}. Nothing was typed")).await,
        Err(_) => notice(socket, "the terminal did not answer. Nothing was typed").await,
    }
}

/// Sends a [`TerminalServerMsg::Notice`].
async fn notice(socket: &mut WebSocket, message: &str) -> Next {
    let notice = TerminalServerMsg::Notice {
        message: message.to_owned(),
    };
    match send(socket, &notice).await {
        Ok(()) => Next::Go,
        Err(()) => Next::Close(1001, "gone"),
    }
}

/// Closes the socket with `code` and `reason`.
async fn close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    let _ = socket.send(Message::Close(Some(frame))).await;
}

/// Sends one message as JSON text.
async fn send(socket: &mut WebSocket, message: &TerminalServerMsg) -> Result<(), ()> {
    let text = serde_json::to_string(message).map_err(|_| ())?;
    socket
        .send(Message::Text(text.into()))
        .await
        .map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::expect_used)]
    fn delta_of(before: &str, after: &str) -> LineDelta {
        line_delta(before, after).expect("a delta")
    }

    fn lines(from: usize, to: usize) -> String {
        (from..to)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What a page does with a delta: drop, keep, then the tail.
    fn apply(before: &str, delta: &LineDelta) -> String {
        let old: Vec<&str> = before.split('\n').collect();
        let (drop, keep) = (delta.drop as usize, delta.keep as usize);
        let mut out: Vec<&str> = old[drop..drop + keep].to_vec();
        out.extend(delta.tail.split('\n'));
        out.join("\n")
    }

    #[test]
    fn lines_that_scrolled_in_are_a_small_tail() {
        let before = lines(0, 500);
        let after = lines(0, 508);
        let delta = delta_of(&before, &after);
        assert_eq!((delta.drop, delta.keep), (0, 500));
        assert_eq!(delta.tail, lines(500, 508));
        assert_eq!(apply(&before, &delta), after);
    }

    #[test]
    fn lines_that_scrolled_off_the_top_are_dropped() {
        let before = lines(0, 500);
        let after = format!("{}\nstatus line", lines(8, 500));
        let delta = delta_of(&before, &after);
        assert_eq!((delta.drop, delta.keep), (8, 492));
        assert_eq!(delta.tail, "status line");
        assert_eq!(apply(&before, &delta), after);
    }

    #[test]
    fn a_changed_visible_screen_is_in_the_tail() {
        let before = format!("{}\nprompt 1\nspinner a", lines(0, 300));
        let after = format!("{}\nprompt 2\nspinner b", lines(0, 300));
        let delta = delta_of(&before, &after);
        assert_eq!((delta.drop, delta.keep), (0, 300));
        assert_eq!(delta.tail, "prompt 2\nspinner b");
        assert_eq!(apply(&before, &delta), after);
    }

    #[test]
    fn nothing_in_common_or_nothing_saved_is_a_whole_screen() {
        assert_eq!(line_delta(&lines(0, 500), &lines(1000, 1500)), None);
        // Short screens: the tail is not clearly smaller.
        assert_eq!(line_delta("a\nbb", "a\ncc"), None);
        // The new screen is a prefix of the old one: no tail to send.
        assert_eq!(line_delta(&lines(0, 500), &lines(0, 400)), None);
    }

    #[test]
    fn a_screen_past_the_cap_loses_its_start_on_a_character_boundary() {
        let text = "é".repeat(MAX_SCREEN); // two bytes each
        let (shown, cut) = cap_screen(&text);
        assert!(cut);
        assert!(shown.len() <= MAX_SCREEN);
        assert!(shown.chars().all(|c| c == 'é'));
        let (whole, cut) = cap_screen("short");
        assert_eq!(whole, "short");
        assert!(!cut);
    }

    #[test]
    fn the_rate_window_forgets_old_messages() {
        let start = Instant::now();
        let mut times = VecDeque::new();
        for _ in 0..INPUT_BURST {
            assert!(!rate_exceeded(&mut times, start));
        }
        assert!(rate_exceeded(&mut times, start), "the 201st in a window");
        let later = start + INPUT_WINDOW + Duration::from_secs(1);
        assert!(!rate_exceeded(&mut times, later), "the window moved on");
    }

    #[test]
    fn only_named_keys_parse() {
        assert_eq!(TermKey::parse("ctrl+c"), Some(TermKey::CtrlC));
        assert_eq!(TermKey::parse("enter"), Some(TermKey::Enter));
        assert_eq!(TermKey::parse("ctrl+d"), None);
        assert_eq!(TermKey::parse("a"), None);
    }

    #[test]
    fn a_still_screen_is_looked_at_less_and_less_often() {
        assert_eq!(poll_after(0), POLL);
        assert_eq!(
            poll_after(STILL_FAST - 1),
            POLL,
            "two seconds at the fast pace"
        );
        assert_eq!(poll_after(STILL_FAST), POLL * 2);
        assert_eq!(poll_after(STILL_FAST + 1), POLL * 4);
        assert_eq!(poll_after(STILL_FAST + 2), POLL_IDLE);
        assert_eq!(poll_after(u32::MAX), POLL_IDLE);
    }

    /// A host that counts its reads.
    struct Counting(AtomicUsize);

    impl TerminalHost for Counting {
        fn resolve(&self, _space: &str, _pane: Option<&str>) -> Result<String, String> {
            Ok("p1".into())
        }
        fn read(&self, pane: &str, _lines: usize) -> Result<String, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(format!("screen of {pane}"))
        }
        fn write(&self, _pane: &str, _text: &str) -> Result<(), String> {
            Ok(())
        }
        fn keys(&self, _pane: &str, _keys: &[TermKey]) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn sockets_on_one_pane_share_a_read() {
        let host = Arc::new(Counting(AtomicUsize::new(0)));
        let port = TerminalPort::with(host.clone());
        assert_eq!(
            port.read_shared(host.as_ref(), "p1").unwrap(),
            "screen of p1"
        );
        assert_eq!(
            port.read_shared(host.as_ref(), "p1").unwrap(),
            "screen of p1"
        );
        assert_eq!(
            host.0.load(Ordering::SeqCst),
            1,
            "the second socket used the first read"
        );
        port.read_shared(host.as_ref(), "p2").unwrap();
        assert_eq!(
            host.0.load(Ordering::SeqCst),
            2,
            "another pane is its own read"
        );
    }

    #[test]
    fn places_are_capped_and_given_back() {
        let open = Arc::new(AtomicUsize::new(0));
        let held: Vec<_> = (0..MAX_SOCKETS)
            .filter_map(|_| Place::take(&open))
            .collect();
        assert_eq!(held.len(), MAX_SOCKETS);
        assert!(Place::take(&open).is_none());
        drop(held);
        assert!(Place::take(&open).is_some());
    }
}
