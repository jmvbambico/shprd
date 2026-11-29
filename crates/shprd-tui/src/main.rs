//! `shprd-tui`: the terminal client binary (its own bin, not a `shprd` subcommand).
//!
//! It does no I/O of its own beyond the keyboard and the screen: the state
//! directory is resolved here, and everything else — the socket, the snapshots,
//! the reconnect — is [`shprd_tui::feed`], folded by [`shprd_tui::view`]. A
//! service that stops answering turns into a banner and a reconnect, never a
//! frozen frame, because nothing that can block runs on the drawing thread.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyEventKind};
use shprd_tui::app::App;
use shprd_tui::client::state_dir;
use shprd_tui::feed::{Feed, FeedEvent};
use shprd_tui::view::{Effect, ViewModel};

/// How often the frame is redrawn, and the keyboard read, ms.
const FRAME: Duration = Duration::from_millis(100);

fn main() -> Result<()> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")?;
    let xdg = std::env::var("XDG_STATE_HOME").ok();
    let dir = state_dir(&home, xdg.as_deref());
    let repo = std::env::current_dir()
        .ok()
        .map(|p| p.display().to_string());

    let mut app = App::new();
    let mut model = ViewModel::new();
    let feed = Feed::spawn(dir, repo);
    feed.refresh();

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app, &mut model, &feed);
    ratatui::restore();
    result
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Folds everything the worker saw since the last frame into the view.
fn drain(app: &mut App, model: &mut ViewModel, feed: &Feed) {
    while let Some(event) = feed.try_recv() {
        match event {
            FeedEvent::Hello { seq } => model.hello(seq, now_ms()),
            FeedEvent::Heard => model.heard(now_ms()),
            FeedEvent::Change(change) => {
                if model.change(*change, now_ms()) == Effect::Refetch {
                    feed.refresh();
                }
            }
            FeedEvent::Snapshot(snapshot) => model.snapshot(*snapshot, now_ms()),
            FeedEvent::Acted { what, result } => {
                app.acted(&what, result);
                feed.refresh();
            }
            FeedEvent::Gone { reason } => model.away(reason, now_ms()),
        }
    }
    let was_live = model.view().link.is_live();
    model.tick(now_ms());
    // The board just went stale with the socket still open: a silent socket is
    // a dead one, so open another rather than wait on it.
    if was_live && !model.view().link.is_live() {
        feed.reconnect();
    }
    app.view = model.view().clone();
}

fn run(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    model: &mut ViewModel,
    feed: &Feed,
) -> Result<()> {
    while !app.quit {
        drain(app, model, feed);
        terminal.draw(|frame| app.render(frame))?;
        if event::poll(FRAME)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if let Some((what, action)) = app.key(key) {
                        feed.act(what, action);
                    }
                    if std::mem::take(&mut app.refresh) {
                        feed.refresh();
                    }
                }
                // A resize redraws on the next pass; nothing else is ours.
                _ => {}
            }
        }
    }
    Ok(())
}
