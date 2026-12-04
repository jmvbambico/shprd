//! The panels: what a terminal draws of the view model.
//!
//! Each panel renders [`crate::view::View`] and nothing else, so the words, the
//! glyphs and the order are the fold's ([`crate::view`]) and a panel that reads
//! the service itself cannot exist. The layout mirrors the Herdr desktop mods as
//! closely as one character per cell allows.

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use shprd_api::dto::{Action, AskKindDto};

use crate::view::{Tone, View, cut, glyph};

/// The colour a tone is drawn in: the desktop's status tokens
/// (`mods/lib/tokens.js`, dark theme): done and ready green, working sky blue,
/// failed red, waiting yellow, and the greys (queued, to do, scheduled).
pub(crate) fn color(tone: Tone) -> Color {
    match tone {
        Tone::Dim => Color::DarkGray,
        Tone::Blue => Color::Rgb(0x5f, 0xd7, 0xff),
        Tone::Waiting => Color::Rgb(0xf5, 0xb5, 0x44),
        Tone::Green => Color::Rgb(0x3d, 0xd6, 0x8c),
        Tone::Failed => Color::Rgb(0xd7, 0x5f, 0x5f),
    }
}

/// How wide the id column is, the mods' `ref` cap.
pub(crate) const ID_MAX: usize = 14;

/// What a panel did with a key.
#[derive(Debug, Default)]
pub struct Keyed {
    /// Whether the panel took the key, so the app does not.
    pub handled: bool,
    /// An action to post, with the word the footer reports it by.
    pub action: Option<(String, Action)>,
    /// A line for the footer.
    pub note: Option<String>,
}

impl Keyed {
    /// The key was the panel's and nothing more happens.
    pub fn handled() -> Self {
        Self {
            handled: true,
            ..Self::default()
        }
    }

    /// The key was the panel's and the footer says `note`.
    pub fn note(note: impl Into<String>) -> Self {
        Self {
            handled: true,
            note: Some(note.into()),
            ..Self::default()
        }
    }

    /// The key posts `action`.
    pub fn act(what: String, action: Action) -> Self {
        Self {
            handled: true,
            action: Some((what, action)),
            note: None,
        }
    }
}

/// One screen of the TUI.
pub trait Panel {
    /// The tab title.
    fn title(&self) -> &'static str;
    /// Handles a key; a panel with no keys leaves it to the app.
    fn key(&mut self, _key: KeyEvent, _view: &View) -> Keyed {
        Keyed::default()
    }
    /// Draws the panel into `area`.
    fn render(&self, frame: &mut Frame, area: Rect, view: &View);
}

/// The chat panel, which is not built yet: it says what it will hold.
pub struct Chat;

impl Panel for Chat {
    fn title(&self) -> &'static str {
        "Chat"
    }

    fn render(&self, frame: &mut Frame, area: Rect, view: &View) {
        let note = match &view.run {
            Some(run) => format!(
                "Chat panel (not built yet)\n\nrun {} · {} → {}",
                run.id, run.base_branch, run.integration_branch
            ),
            None => "Chat panel (not built yet)\n\nno run has started".to_owned(),
        };
        frame.render_widget(
            Paragraph::new(note)
                .block(Block::default().borders(Borders::ALL).title("Chat"))
                .wrap(Wrap { trim: true }),
            area,
        );
    }
}

/// What waits on the person and only on them: answer asks, decision cards and
/// Accept, with the protected-path flag where Accept would land it.
pub struct NeedsYou {
    scroll: std::cell::Cell<u16>,
}

impl NeedsYou {
    /// The panel, at its top.
    pub fn new() -> Self {
        Self {
            scroll: std::cell::Cell::new(0),
        }
    }
}

impl Default for NeedsYou {
    fn default() -> Self {
        Self::new()
    }
}

impl Panel for NeedsYou {
    fn key(&mut self, key: KeyEvent, _view: &View) -> Keyed {
        use crossterm::event::KeyCode;
        let at = self.scroll.get();
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.scroll.set(at.saturating_add(1)),
            KeyCode::Up | KeyCode::Char('k') => self.scroll.set(at.saturating_sub(1)),
            KeyCode::PageDown => self.scroll.set(at.saturating_add(10)),
            KeyCode::PageUp => self.scroll.set(at.saturating_sub(10)),
            _ => return Keyed::default(),
        }
        Keyed::handled()
    }

    fn title(&self) -> &'static str {
        "Needs you"
    }

    fn render(&self, frame: &mut Frame, area: Rect, view: &View) {
        let red = Style::default().fg(color(Tone::Waiting));
        let dim = Style::default().fg(Color::DarkGray);
        let dot = format!("{} ", glyph(shprd_api::dto::DerivedStatusDto::NeedsYou));
        let mut lines = Vec::new();
        let now_ms = crate::view::wall_clock_ms();
        if let Some(list) = &view.needs_you {
            // The service's own list: the rows are the ones its count counts.
            for item in &list.items {
                use shprd_api::dto::NeedsYouKindDto as K;
                let task = item.task.as_deref();
                match item.kind {
                    K::Ready => {
                        let title = task
                            .and_then(|id| {
                                view.groups
                                    .iter()
                                    .flat_map(|group| &group.tasks)
                                    .find(|row| row.id == id)
                            })
                            .map_or(item.text.as_str(), |row| row.title.as_str());
                        lines.push(Line::from(vec![
                            Span::styled(
                                format!("{} ", glyph(shprd_api::dto::DerivedStatusDto::Ready)),
                                Style::default().fg(color(Tone::Waiting)),
                            ),
                            Span::styled(
                                format!("{:<9} ", cut(task.unwrap_or("run"), ID_MAX)),
                                dim,
                            ),
                            Span::raw(format!("Accept: {title}")),
                        ]));
                        if let Some(paths) = task.and_then(|id| view.protected.get(id)) {
                            lines.push(Line::from(Span::styled(
                                format!(
                                    "            Touches protected paths: {}",
                                    paths.join(", ")
                                ),
                                Style::default().fg(Color::Yellow),
                            )));
                        }
                    }
                    K::IntegrationPr => lines.push(Line::from(vec![
                        Span::styled(dot.clone(), red),
                        Span::styled(format!("{:<9} ", "run"), dim),
                        Span::raw(item.text.clone()),
                    ])),
                    _ => {
                        lines.push(Line::from(vec![
                            Span::styled(dot.clone(), red),
                            Span::styled(
                                format!("{:<9} ", cut(task.unwrap_or("run"), ID_MAX)),
                                dim,
                            ),
                            Span::raw(item.text.clone()),
                        ]));
                        // An open ask of the task: its choices sit under the row.
                        for ask in view.asks.iter().filter(|ask| {
                            Some(ask.task.as_str()) == task
                                && crate::view::ask_is_open(ask, now_ms)
                                && !ask.options.is_empty()
                        }) {
                            lines.push(Line::from(Span::styled(
                                format!("            {}", ask.options.join(" / ")),
                                dim,
                            )));
                        }
                    }
                }
            }
        } else {
            for ask in view
                .asks
                .iter()
                .filter(|ask| crate::view::ask_is_open(ask, now_ms))
            {
                lines.push(Line::from(vec![
                    Span::styled(dot.clone(), red),
                    Span::styled(format!("{:<9} ", cut(&ask.task, ID_MAX)), dim),
                    Span::raw(format!("{}: {}", kind(ask.kind), ask.text)),
                ]));
                if !ask.options.is_empty() {
                    lines.push(Line::from(Span::styled(
                        format!("            {}", ask.options.join(" / ")),
                        dim,
                    )));
                }
            }
            for need in view.needs.iter().filter(|need| need.for_you) {
                let who = need.task.clone().unwrap_or_else(|| "run".to_owned());
                lines.push(Line::from(vec![
                    Span::styled(dot.clone(), red),
                    Span::styled(format!("{:<9} ", cut(&who, ID_MAX)), dim),
                    Span::raw(need.body.clone()),
                ]));
                if !need.actions.is_empty() {
                    lines.push(Line::from(Span::styled(
                        format!("            {}", need.actions.join(" / ")),
                        dim,
                    )));
                }
            }
            let accepts = view
                .groups
                .iter()
                .filter(|group| group.status == shprd_api::dto::DerivedStatusDto::Ready)
                .flat_map(|group| &group.tasks)
                .filter(|task| task.for_you);
            for task in accepts {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{} ", glyph(task.status)),
                        Style::default().fg(color(task.tone)),
                    ),
                    Span::styled(format!("{:<9} ", cut(&task.id, ID_MAX)), dim),
                    Span::raw(format!("Accept: {}", task.title)),
                ]));
                if let Some(paths) = view.protected.get(&task.id) {
                    lines.push(Line::from(Span::styled(
                        format!("            Touches protected paths: {}", paths.join(", ")),
                        Style::default().fg(Color::Yellow),
                    )));
                }
            }
            if view.integration_pr.is_some() {
                lines.push(Line::from(vec![
                    Span::styled(dot.clone(), red),
                    Span::styled(format!("{:<9} ", "run"), dim),
                    Span::raw("Accept: the integration pull request"),
                ]));
            }
        }
        if lines.is_empty() {
            lines.push(Line::from(Span::styled(
                match &view.link {
                    crate::view::Link::Live => "nothing is waiting for you",
                    _ => "no board yet",
                },
                dim,
            )));
        }
        let block = Block::default().borders(Borders::ALL).title("Needs you");
        // The scroll stops where the last row meets the bottom edge.
        let wide = usize::from(block.inner(area).width).max(1);
        let total: usize = lines.iter().map(|l| l.width().div_ceil(wide).max(1)).sum();
        let room = usize::from(block.inner(area).height);
        let max = u16::try_from(total.saturating_sub(room)).unwrap_or(u16::MAX);
        self.scroll.set(self.scroll.get().min(max));
        frame.render_widget(
            Paragraph::new(lines)
                .block(block)
                .wrap(Wrap { trim: true })
                .scroll((self.scroll.get(), 0)),
            area,
        );
    }
}

/// What an ask's kind reads as.
fn kind(kind: AskKindDto) -> &'static str {
    match kind {
        AskKindDto::Question => "question",
        AskKindDto::Permission => "permission",
        AskKindDto::Plan => "plan",
        AskKindDto::Unknown => "request",
    }
}

/// The settings panel's tab. Its body is [`crate::settings::SettingsState`]'s,
/// which owns the edit in flight; this only holds the tab title and draws the
/// empty frame when asked without that state.
pub struct Settings;

impl Panel for Settings {
    fn title(&self) -> &'static str {
        "Settings"
    }

    fn render(&self, frame: &mut Frame, area: Rect, _view: &View) {
        crate::settings::SettingsState::default().render(frame, area);
    }
}

/// The registry: tasks, chat, needs you, settings, in tab order.
pub fn registry() -> Vec<Box<dyn Panel>> {
    vec![
        Box::new(crate::tasks::TasksPanel::new()),
        Box::new(Chat),
        Box::new(NeedsYou::new()),
        Box::new(Settings),
    ]
}
