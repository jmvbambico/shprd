//! `shprd-tui`: the terminal client binary (its own bin, not a `shprd` subcommand).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use shprd_tui::app::App;
use shprd_tui::client::{Client, state_dir};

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
    let mut client = Client::connect(&dir, repo.clone());
    refresh(&mut app, &mut client, &dir, &repo);

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app, &mut client, &dir, &repo);
    ratatui::restore();
    result
}

fn refresh(
    app: &mut App,
    client: &mut Result<Client, shprd_tui::client::ClientError>,
    dir: &std::path::Path,
    repo: &Option<String>,
) {
    if client.is_err() {
        *client = Client::connect(dir, repo.clone());
    }
    let result = match client.as_ref() {
        Ok(c) => c.state(),
        Err(err) => Err(shprd_tui::client::ClientError::Request(err.to_string())),
    };
    match result {
        Ok(snapshot) => {
            app.model.snapshot = Some(snapshot);
            app.model.error = None;
        }
        Err(err) => {
            // A dead service changes its id; reconnect on the next pass.
            app.model.error = Some(err.to_string());
            *client = Client::connect(dir, repo.clone());
        }
    }
}

fn run(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    client: &mut Result<Client, shprd_tui::client::ClientError>,
    dir: &std::path::Path,
    repo: &Option<String>,
) -> Result<()> {
    let mut idle = 0;
    while !app.quit {
        terminal.draw(|f| app.render(f))?;
        if event::poll(Duration::from_millis(250))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => app.quit = true,
                        KeyCode::Tab | KeyCode::Right => app.next(),
                        KeyCode::BackTab | KeyCode::Left => app.prev(),
                        KeyCode::Char('r') => idle = 20,
                        _ => {}
                    }
                }
            }
        } else {
            idle += 1;
        }
        if idle >= 20 {
            idle = 0;
            refresh(app, client, dir, repo);
        }
    }
    Ok(())
}
