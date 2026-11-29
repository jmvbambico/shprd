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
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use shprd_tui::app::App;
use shprd_tui::chat::ChatWorker;
use shprd_tui::client::state_dir;
use shprd_tui::feed::{Feed, FeedEvent};
use shprd_tui::settings::{Command as SettingsCommand, SettingsWorker};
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
    let mut feed = Feed::spawn(dir.clone(), repo.clone());
    let chat = ChatWorker::spawn(dir.clone(), repo.clone());
    let settings = SettingsWorker::spawn(dir, repo);
    feed.refresh();

    let mut terminal = ratatui::init();
    let result = run(
        &mut terminal,
        &mut app,
        &mut model,
        &mut feed,
        chat.as_ref().ok(),
        settings.as_ref().ok(),
    );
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
            FeedEvent::Changes(changes) => model.changes(&changes),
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

/// Hands a command to the chat thread, or says why it cannot.
fn submit(app: &mut App, chat: Option<&ChatWorker>, command: shprd_tui::chat::Command) {
    let result = match chat {
        Some(chat) => chat.submit(command),
        None => Err("chat is unavailable: its thread could not start".to_owned()),
    };
    if let Err(reason) = result {
        app.chat.error = Some(reason);
    }
}

/// Folds what the chat thread saw, and asks for the next read when one is due.
fn pump_chat(app: &mut App, chat: Option<&ChatWorker>) {
    let Some(worker) = chat else { return };
    while let Some(event) = worker.try_recv() {
        app.chat.apply(event);
    }
    if app.on_chat()
        && let Some(command) = app.chat.due(now_ms())
    {
        submit(app, chat, command);
    }
}

/// Hands a command to the settings thread, or says why it cannot.
fn submit_settings(app: &mut App, worker: Option<&SettingsWorker>, command: SettingsCommand) {
    let result = match worker {
        Some(worker) => worker.submit(command),
        None => Err("settings are unavailable: their thread could not start".to_owned()),
    };
    if let Err(reason) = result {
        app.settings.busy = false;
        app.settings.error = Some(reason);
    }
}

/// Folds what the settings thread saw, and asks for the first read when due.
fn pump_settings(app: &mut App, worker: Option<&SettingsWorker>) {
    if let Some(worker) = worker {
        while let Some(event) = worker.try_recv() {
            app.settings.apply(event);
        }
    }
    if app.on_settings()
        && app.settings.error.is_none()
        && let Some(command) = app.settings.due()
    {
        submit_settings(app, worker, command);
    }
}

fn run(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    model: &mut ViewModel,
    feed: &mut Feed,
    chat: Option<&ChatWorker>,
    settings: Option<&SettingsWorker>,
) -> Result<()> {
    while !app.quit {
        drain(app, model, feed);
        if !app.view.link.is_live() {
            // A feed thread that never started is started again here.
            feed.retry();
        }
        pump_chat(app, chat);
        pump_settings(app, settings);
        terminal.draw(|frame| app.render(frame))?;
        if event::poll(FRAME)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press && app.on_chat() => {
                    match key.code {
                        KeyCode::Tab | KeyCode::Right => app.next(),
                        KeyCode::BackTab | KeyCode::Left => app.prev(),
                        KeyCode::Esc if app.chat.input.is_empty() => app.quit = true,
                        _ => {
                            if let Some(command) = app.chat.key(key, &app.view) {
                                submit(app, chat, command);
                            }
                        }
                    }
                }
                Event::Key(key) if key.kind == KeyEventKind::Press && app.on_settings() => {
                    if app.settings.is_editing() {
                        if let Some(command) = app.settings.key(key) {
                            submit_settings(app, settings, command);
                        }
                    } else {
                        match key.code {
                            KeyCode::Char('q') | KeyCode::Esc => app.quit = true,
                            KeyCode::Tab | KeyCode::Right => app.next(),
                            KeyCode::BackTab | KeyCode::Left => app.prev(),
                            _ => {
                                if let Some(command) = app.settings.key(key) {
                                    submit_settings(app, settings, command);
                                }
                            }
                        }
                    }
                }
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
