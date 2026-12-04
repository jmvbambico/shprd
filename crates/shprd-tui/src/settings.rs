//! The Settings panel: every settings key, its value and the layer it came from
//! (the names `shprd settings show` prints), and a way to write one.
//!
//! [`SettingsState`] is pure: it folds [`SettingsEvent`]s and turns keys into
//! [`Command`]s, so a test draws a screen and drives a whole edit from fixtures.
//! The blocking requests run on [`SettingsWorker`]'s own thread, never on the
//! drawing thread. A write goes to the person's own defaults (`you`) or, with
//! `s`, to this repository's entry; the repository's committed file is never
//! written from here, as the service refuses it too.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use serde_json::Value;
use shprd_api::dto::{
    SettingsDto, SettingsOutcomeDto, SettingsPutDto, SettingsSourceDto, SettingsWriteDto,
};

use crate::client::Client;

/// Where a write lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Target {
    /// The person's own defaults.
    #[default]
    Personal,
    /// This repository's entry in the person's settings.
    Repo,
}

impl Target {
    fn flip(self) -> Self {
        match self {
            Self::Personal => Self::Repo,
            Self::Repo => Self::Personal,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Personal => "personal (you)",
            Self::Repo => "this repository (repo_entry)",
        }
    }
}

/// One request for the worker.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// `GET /api/settings`.
    Fetch,
    /// `PUT /api/settings`.
    Put(SettingsPutDto),
}

/// What the worker saw.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingsEvent {
    /// The settings, as they resolve.
    Loaded(Box<SettingsDto>),
    /// A write went through.
    Written(Box<SettingsWriteDto>),
    /// A request failed.
    Failed {
        /// What was being done.
        what: String,
        /// Why not.
        reason: String,
    },
}

/// The name of a layer, as `shprd settings show` prints it.
pub fn source_name(source: Option<SettingsSourceDto>) -> &'static str {
    match source {
        Some(SettingsSourceDto::Task) => "task",
        Some(SettingsSourceDto::RepoEntry) => "repo_entry",
        Some(SettingsSourceDto::You) => "you",
        Some(SettingsSourceDto::Legacy) => "legacy",
        Some(SettingsSourceDto::RepoFile) => "repo_file",
        Some(SettingsSourceDto::BuiltIn) => "built_in",
        Some(SettingsSourceDto::Unknown) => "a newer layer",
        None => "unset",
    }
}

/// A value as a line shows it: strings quoted, lists in brackets, `unset` for
/// nothing.
pub fn show(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "(unset)".to_owned(),
        Some(other) => other.to_string(),
    }
}

/// What typed `text` means for a key whose value is now `current`: the type
/// follows the current value, so `tasks.max_running` takes a number and
/// `tasks.merge` a word. `None` means the text is empty (remove the key).
pub fn parse_value(current: Option<&Value>, text: &str) -> Option<Value> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(match current {
        Some(Value::Bool(_)) => match text {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            other => Value::String(other.to_owned()),
        },
        Some(Value::Number(_)) => text
            .parse::<i64>()
            .map_or_else(|_| Value::String(text.to_owned()), Value::from),
        Some(Value::Array(_)) => Value::Array(
            text.split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(|part| Value::String(part.to_owned()))
                .collect(),
        ),
        _ => Value::String(text.to_owned()),
    })
}

/// The Settings panel's state.
#[derive(Debug, Default)]
pub struct SettingsState {
    /// The settings as last read.
    pub doc: Option<SettingsDto>,
    /// The highlighted row.
    pub selected: usize,
    /// Where a write lands.
    pub target: Target,
    /// The text being typed, while a row is being edited.
    pub editing: Option<String>,
    /// What the last write did.
    pub notice: Option<String>,
    /// Why the last request failed.
    pub error: Option<String>,
    /// A request is out: ask for no other.
    pub busy: bool,
    /// The key a first `d` was pressed on: the second one removes it.
    confirm_remove: Option<String>,
    /// When the first `d` was pressed: a held key repeats before a person
    /// could have decided, so a second press under 300 ms is not one.
    confirm_at: Option<std::time::Instant>,
}

impl SettingsState {
    /// Folds one thing the worker saw.
    pub fn apply(&mut self, event: SettingsEvent) {
        self.busy = false;
        match event {
            SettingsEvent::Loaded(doc) => {
                self.error = None;
                self.install(*doc);
            }
            SettingsEvent::Written(write) => {
                self.error = None;
                let key = self
                    .current()
                    .map(|row| row.key.clone())
                    .unwrap_or_default();
                self.notice = Some(format!("{key}: {}", outcome(write.outcome)));
                self.install(write.settings);
            }
            SettingsEvent::Failed { what, reason } => {
                self.error = Some(format!("{what}: {reason}"));
            }
        }
    }

    fn install(&mut self, doc: SettingsDto) {
        self.selected = self.selected.min(doc.values.len().saturating_sub(1));
        self.doc = Some(doc);
    }

    fn current(&self) -> Option<&shprd_api::dto::SettingsValueDto> {
        self.doc.as_ref()?.values.get(self.selected)
    }

    /// The first read, asked for when the panel is shown and has nothing yet.
    pub fn due(&mut self) -> Option<Command> {
        if self.doc.is_none() && !self.busy {
            self.busy = true;
            return Some(Command::Fetch);
        }
        None
    }

    /// One key on this panel. Navigation keys that leave the panel are the
    /// caller's; a key typed into an edit is ours.
    pub fn key(&mut self, key: KeyEvent) -> Option<Command> {
        if let Some(text) = self.editing.as_mut() {
            match key.code {
                KeyCode::Esc => self.editing = None,
                KeyCode::Enter => {
                    let typed = std::mem::take(text);
                    self.editing = None;
                    return self.write(parse_value(self.current()?.value.as_ref(), &typed));
                }
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    text.push(c);
                }
                _ => {}
            }
            return None;
        }
        let len = self.doc.as_ref().map_or(0, |doc| doc.values.len());
        if !matches!(key.code, KeyCode::Char('d') | KeyCode::Delete) {
            self.confirm_remove = None;
        }
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(len.saturating_sub(1));
            }
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::PageDown => self.selected = (self.selected + 10).min(len.saturating_sub(1)),
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(10),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = len.saturating_sub(1),
            KeyCode::Char('s') => self.target = self.target.flip(),
            KeyCode::Char('e') | KeyCode::Enter if self.current().is_some() => {
                self.notice = None;
                self.editing = Some(String::new());
            }
            KeyCode::Char('d') | KeyCode::Delete if self.current().is_some() => {
                let key_name = self.current().map(|row| row.key.clone());
                let armed = self.confirm_remove.take() == key_name;
                let at = self.confirm_at.take();
                if armed {
                    if at.is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(300)) {
                        // Auto-repeat: still waiting for a real second press.
                        self.confirm_remove = key_name;
                        self.confirm_at = at;
                        return None;
                    }
                    return self.write(None);
                }
                self.confirm_at = Some(std::time::Instant::now());
                self.notice = Some(format!(
                    "press d again to remove {}",
                    key_name.as_deref().unwrap_or("")
                ));
                self.confirm_remove = key_name;
                return None;
            }
            KeyCode::Char('R') if !self.busy => {
                self.busy = true;
                return Some(Command::Fetch);
            }
            _ => {}
        }
        None
    }

    /// Whether a key is being typed into an edit, so `q` and the arrows are
    /// text, not navigation.
    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    fn write(&mut self, value: Option<Value>) -> Option<Command> {
        let key = self.current()?.key.clone();
        self.busy = true;
        self.notice = None;
        Some(Command::Put(SettingsPutDto {
            key,
            value,
            for_repo: self.target == Target::Repo,
            also: Vec::new(),
        }))
    }

    /// Draws the panel.
    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let [head, list, foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(4),
        ])
        .areas(area);
        let block = Block::default().borders(Borders::ALL).title("Settings");
        let inner = block.inner(list);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw("writes go to: "),
                Span::styled(
                    self.target.label(),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled("  (s switches)", Style::default().fg(Color::DarkGray)),
            ])),
            head,
        );
        frame.render_widget(block, list);
        match &self.doc {
            None => frame.render_widget(
                Paragraph::new(if self.busy {
                    "reading the settings…"
                } else {
                    "no settings yet"
                })
                .style(Style::default().fg(Color::DarkGray)),
                inner,
            ),
            Some(doc) => {
                let items: Vec<ListItem> = doc
                    .values
                    .iter()
                    .map(|row| {
                        let unset = row.value.is_none();
                        let dim = Style::default().fg(Color::DarkGray);
                        ListItem::new(Line::from(vec![
                            Span::raw(format!("{:<34} ", row.key)),
                            Span::styled(
                                format!("{:<26} ", show(row.value.as_ref())),
                                if unset { dim } else { Style::default() },
                            ),
                            Span::styled(source_name(row.source), dim),
                        ]))
                    })
                    .collect();
                let mut state = ListState::default().with_selected(Some(self.selected));
                frame.render_stateful_widget(
                    List::new(items)
                        .highlight_style(Style::default().add_modifier(Modifier::REVERSED)),
                    inner,
                    &mut state,
                );
            }
        }
        frame.render_widget(
            Paragraph::new(self.footer()).wrap(Wrap { trim: true }),
            foot,
        );
    }

    fn footer(&self) -> Vec<Line<'static>> {
        let red = Style::default().fg(Color::LightRed);
        let yellow = Style::default().fg(Color::Yellow);
        let mut lines = Vec::new();
        if let Some(text) = &self.editing {
            let key = self
                .current()
                .map(|row| row.key.clone())
                .unwrap_or_default();
            lines.push(Line::from(format!(
                "{key} = {text}▏   enter writes · empty removes · esc cancels"
            )));
        } else {
            lines.push(Line::from(Span::styled(
                "↑↓ move · enter/e edit · d remove from the target · s target · R reload",
                Style::default().fg(Color::DarkGray),
            )));
        }
        if let Some(error) = &self.error {
            lines.push(Line::from(Span::styled(error.clone(), red)));
        }
        if let Some(notice) = &self.notice {
            lines.push(Line::from(Span::styled(
                notice.clone(),
                Style::default().fg(Color::LightGreen),
            )));
        }
        if let Some(doc) = &self.doc {
            for problem in &doc.problems {
                lines.push(Line::from(Span::styled(problem.clone(), red)));
            }
            if let Some(why) = &doc.not_checked {
                lines.push(Line::from(Span::styled(
                    format!("roles not checked: {why}"),
                    yellow,
                )));
            }
        }
        lines
    }
}

fn outcome(outcome: SettingsOutcomeDto) -> &'static str {
    match outcome {
        SettingsOutcomeDto::Stored => "stored",
        SettingsOutcomeDto::EqualToInherited => "same as what it inherits, nothing stored",
        SettingsOutcomeDto::Removed => "removed, it inherits again",
        SettingsOutcomeDto::WasUnset => "was not set there, nothing to remove",
        SettingsOutcomeDto::Unknown => {
            "done (the service reported a result this client does not know)"
        }
    }
}

fn run(client: &Client, command: &Command) -> SettingsEvent {
    match command {
        Command::Fetch => match client.settings() {
            Ok(doc) => SettingsEvent::Loaded(Box::new(doc)),
            Err(err) => SettingsEvent::Failed {
                what: "reading the settings".to_owned(),
                reason: err.to_string(),
            },
        },
        Command::Put(body) => match client.settings_put(body) {
            Ok(write) => SettingsEvent::Written(Box::new(write)),
            Err(err) => SettingsEvent::Failed {
                what: format!("writing {}", body.key),
                reason: err.to_string(),
            },
        },
    }
}

/// The thread that makes the settings requests.
pub struct SettingsWorker {
    tx: Option<Sender<Command>>,
    events: Receiver<SettingsEvent>,
    _worker: Option<JoinHandle<()>>,
}

impl SettingsWorker {
    /// Starts the thread; one that cannot start is an error the caller shows.
    pub fn spawn(dir: PathBuf, repo: Option<String>) -> std::io::Result<Self> {
        let (tx, rx) = channel::<Command>();
        let (etx, events) = channel();
        let worker = thread::Builder::new()
            .name("shprd-tui-settings".to_owned())
            .spawn(move || {
                let mut client: Option<Client> = None;
                while let Ok(command) = rx.recv() {
                    if client.is_none() {
                        match Client::connect(&dir, repo.clone()) {
                            Ok(c) => client = Some(c),
                            Err(err) => {
                                let _ = etx.send(SettingsEvent::Failed {
                                    what: "reaching the service".to_owned(),
                                    reason: err.to_string(),
                                });
                                continue;
                            }
                        }
                    }
                    let Some(c) = client.as_ref() else { continue };
                    let event = run(c, &command);
                    if matches!(event, SettingsEvent::Failed { .. }) {
                        client = None;
                    }
                    if etx.send(event).is_err() {
                        return;
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            events,
            _worker: Some(worker),
        })
    }

    /// Hands a command to the thread.
    pub fn submit(&self, command: Command) -> Result<(), String> {
        self.tx
            .as_ref()
            .ok_or_else(|| "settings are unavailable".to_owned())?
            .send(command)
            .map_err(|_| "settings are unavailable".to_owned())
    }

    /// The next event, if one is waiting.
    pub fn try_recv(&self) -> Option<SettingsEvent> {
        self.events.try_recv().ok()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;
    use shprd_api::dto::SettingsValueDto;

    fn row(key: &str, value: Option<Value>, source: Option<SettingsSourceDto>) -> SettingsValueDto {
        SettingsValueDto {
            key: key.to_owned(),
            value,
            source,
            yours: None,
        }
    }

    /// A small fixture document: roles, task settings, an unset key.
    pub(crate) fn doc() -> SettingsDto {
        SettingsDto {
            repo: Some("shprd test".to_owned()),
            values: vec![
                row(
                    "roles.worker.agent",
                    Some(json!("claude")),
                    Some(SettingsSourceDto::You),
                ),
                row("roles.reviewer.agent", None, None),
                row(
                    "tasks.merge",
                    Some(json!("ask")),
                    Some(SettingsSourceDto::BuiltIn),
                ),
                row(
                    "tasks.max_running",
                    Some(json!(4)),
                    Some(SettingsSourceDto::RepoFile),
                ),
                row(
                    "tasks.review_rounds",
                    Some(json!(2)),
                    Some(SettingsSourceDto::RepoEntry),
                ),
            ],
            problems: vec!["reviewer is the same vendor as the worker".to_owned()],
            not_checked: None,
        }
    }

    fn dump(state: &SettingsState) -> String {
        let mut terminal = Terminal::new(TestBackend::new(90, 16)).unwrap();
        terminal.draw(|f| state.render(f, f.area())).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(state: &mut SettingsState, code: KeyCode) -> Option<Command> {
        state.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn it_draws_each_value_with_its_layer() {
        let mut state = SettingsState::default();
        state.apply(SettingsEvent::Loaded(Box::new(doc())));
        let text = dump(&state);
        for line in [
            "roles.worker.agent                 \"claude\"                   you",
            "roles.reviewer.agent               (unset)                    unset",
            "tasks.merge                        \"ask\"                      built_in",
            "tasks.max_running                  4                          repo_file",
            "tasks.review_rounds                2                          repo_entry",
            "reviewer is the same vendor as the worker",
            "writes go to: personal (you)",
        ] {
            assert!(text.contains(line), "{line:?} missing from:\n{text}");
        }
    }

    #[test]
    fn nothing_loaded_says_so() {
        let mut state = SettingsState::default();
        assert_eq!(state.due(), Some(Command::Fetch));
        assert_eq!(state.due(), None, "one read in flight");
        assert!(dump(&state).contains("reading the settings"));
        state.apply(SettingsEvent::Failed {
            what: "reading the settings".into(),
            reason: "no shprd service is running".into(),
        });
        assert!(dump(&state).contains("no shprd service is running"));
        assert_eq!(state.due(), Some(Command::Fetch), "a failure asks again");
    }

    #[test]
    fn an_edit_is_typed_to_the_keys_current_type() {
        let mut state = SettingsState::default();
        state.apply(SettingsEvent::Loaded(Box::new(doc())));
        for _ in 0..3 {
            press(&mut state, KeyCode::Down);
        }
        press(&mut state, KeyCode::Enter);
        assert!(state.is_editing());
        press(&mut state, KeyCode::Char('2'));
        assert!(dump(&state).contains("tasks.max_running = 2"));
        let put = press(&mut state, KeyCode::Enter).expect("a write");
        assert_eq!(
            put,
            Command::Put(SettingsPutDto {
                key: "tasks.max_running".into(),
                value: Some(json!(2)),
                for_repo: false,
                also: Vec::new(),
            })
        );
        // The repository target and a remove.
        press(&mut state, KeyCode::Char('s'));
        assert!(
            press(&mut state, KeyCode::Char('d')).is_none(),
            "asks first"
        );
        // A repeat at once is not the second press.
        assert!(press(&mut state, KeyCode::Char('d')).is_none());
        std::thread::sleep(std::time::Duration::from_millis(320));
        let put = press(&mut state, KeyCode::Char('d')).expect("a remove");
        assert_eq!(
            put,
            Command::Put(SettingsPutDto {
                key: "tasks.max_running".into(),
                value: None,
                for_repo: true,
                also: Vec::new(),
            })
        );
    }

    #[test]
    fn typing_parses_by_the_current_value() {
        assert_eq!(parse_value(Some(&json!(4)), "7"), Some(json!(7)));
        assert_eq!(parse_value(Some(&json!(true)), "false"), Some(json!(false)));
        assert_eq!(
            parse_value(Some(&json!(["a"])), "b, c"),
            Some(json!(["b", "c"]))
        );
        assert_eq!(parse_value(None, "claude"), Some(json!("claude")));
        assert_eq!(parse_value(Some(&json!("ask")), "  "), None);
    }

    #[test]
    fn a_written_key_shows_its_outcome_and_the_new_layer() {
        let mut state = SettingsState::default();
        state.apply(SettingsEvent::Loaded(Box::new(doc())));
        press(&mut state, KeyCode::Down);
        let mut after = doc();
        after.values[1] = row(
            "roles.reviewer.agent",
            Some(json!("codex")),
            Some(SettingsSourceDto::You),
        );
        after.problems.clear();
        state.apply(SettingsEvent::Written(Box::new(SettingsWriteDto {
            outcome: SettingsOutcomeDto::Stored,
            settings: after,
        })));
        let text = dump(&state);
        assert!(text.contains("roles.reviewer.agent: stored"), "{text}");
        assert!(text.contains("\"codex\""), "{text}");
        assert!(!text.contains("same vendor"), "{text}");
    }

    #[test]
    fn a_refused_write_shows_the_services_words() {
        let mut state = SettingsState::default();
        state.apply(SettingsEvent::Loaded(Box::new(doc())));
        state.apply(SettingsEvent::Failed {
            what: "writing tasks.merge".into(),
            reason: "tasks.merge must be one of auto, ask, checks".into(),
        });
        assert!(dump(&state).contains("tasks.merge must be one of auto, ask, checks"));
    }
}
