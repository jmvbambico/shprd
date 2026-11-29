//! The panels: what a terminal draws of the view model.
//!
//! Each panel renders [`crate::view::View`] and nothing else, so the words, the
//! glyphs and the order are the fold's ([`crate::view`]) and a panel that reads
//! the service itself cannot exist. The layout mirrors the Herdr desktop mods as
//! closely as one character per cell allows.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use shprd_api::dto::AskKindDto;

use crate::view::{Tone, View, cut, glyph, word};

/// The colour a tone is drawn in.
fn color(tone: Tone) -> Color {
    match tone {
        Tone::Dim => Color::DarkGray,
        Tone::Blue => Color::LightCyan,
        Tone::Red => Color::LightRed,
        Tone::Green => Color::LightGreen,
        Tone::Failed => Color::Red,
    }
}

/// How wide the id column is, the mods' `ref` cap.
const ID_MAX: usize = 14;

/// One screen of the TUI.
pub trait Panel {
    /// The tab title.
    fn title(&self) -> &'static str;
    /// Draws the panel into `area`.
    fn render(&self, frame: &mut Frame, area: Rect, view: &View);
}

/// The panel a person lands on: every live task, grouped by its word.
pub struct Tasks;

impl Panel for Tasks {
    fn title(&self) -> &'static str {
        "Tasks"
    }

    fn render(&self, frame: &mut Frame, area: Rect, view: &View) {
        let lines = if view.groups.is_empty() {
            match &view.link {
                crate::view::Link::Live => match &view.hint {
                    Some(hint) => vec![Line::from(hint.clone())],
                    None => vec![Line::from("nothing on the board yet")],
                },
                _ => vec![Line::from("no board yet")],
            }
        } else {
            rows(view)
        };
        frame.render_widget(
            Paragraph::new(lines)
                .block(Block::default().borders(Borders::ALL).title("Tasks"))
                .wrap(Wrap { trim: true }),
            area,
        );
    }
}

/// The Tasks panel's lines: a heading per word, then its rows.
fn rows(view: &View) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for group in &view.groups {
        lines.push(Line::from(vec![
            Span::styled(
                group.word.to_owned(),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" · {}", group.tasks.len()),
                Style::default().fg(Color::DarkGray),
            ),
        ]));
        for task in &group.tasks {
            let mut spans = vec![
                Span::styled(
                    format!("{} ", glyph(task.status)),
                    Style::default().fg(color(task.tone)),
                ),
                Span::styled(
                    format!("{:<9} ", cut(&task.id, ID_MAX)),
                    Style::default().fg(Color::DarkGray),
                ),
                Span::styled(
                    format!("{:<9} ", word(task.status)),
                    Style::default().fg(color(task.tone)),
                ),
                Span::raw(task.line.clone()),
            ];
            if let Some(progress) = task.progress {
                spans.push(Span::styled(
                    format!(" ({progress}%)"),
                    Style::default().fg(Color::DarkGray),
                ));
            }
            lines.push(Line::from(spans));
        }
        lines.push(Line::default());
    }
    if let Some(tick) = &view.last_tick
        && let Some(first) = tick.failed.first()
    {
        lines.push(Line::from(Span::styled(
            format!(
                "last pass failed: {} {}: {}",
                first.task, first.step, first.error
            ),
            Style::default().fg(Color::Red),
        )));
    }
    lines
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
pub struct NeedsYou;

impl Panel for NeedsYou {
    fn title(&self) -> &'static str {
        "Needs you"
    }

    fn render(&self, frame: &mut Frame, area: Rect, view: &View) {
        let red = Style::default().fg(Color::LightRed);
        let dim = Style::default().fg(Color::DarkGray);
        let dot = format!("{} ", glyph(shprd_api::dto::DerivedStatusDto::NeedsYou));
        let mut lines = Vec::new();
        for ask in &view.asks {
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
        if lines.is_empty() {
            lines.push(Line::from(Span::styled(
                match &view.link {
                    crate::view::Link::Live => "nothing is waiting for you",
                    _ => "no board yet",
                },
                dim,
            )));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .block(Block::default().borders(Borders::ALL).title("Needs you"))
                .wrap(Wrap { trim: true }),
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
    }
}

/// The settings panel, which is not built yet: it says what it will hold.
pub struct Settings;

impl Panel for Settings {
    fn title(&self) -> &'static str {
        "Settings"
    }

    fn render(&self, frame: &mut Frame, area: Rect, view: &View) {
        let mut lines = vec![
            Line::from("Settings panel (not built yet)"),
            Line::default(),
        ];
        if view.counts.needs + view.counts.ready > 0 {
            lines.push(Line::from(Span::styled(
                format!(
                    "{} need you · {} ready",
                    view.counts.needs, view.counts.ready
                ),
                Style::default().fg(Color::DarkGray),
            )));
        }
        for need in view.needs.iter().filter(|need| need.for_you) {
            lines.push(Line::from(Span::styled(
                need.body.clone(),
                Style::default().fg(Color::LightRed),
            )));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .block(Block::default().borders(Borders::ALL).title("Settings"))
                .wrap(Wrap { trim: true }),
            area,
        );
    }
}

/// The registry: tasks, chat, needs you, settings, in tab order.
pub fn registry() -> Vec<Box<dyn Panel>> {
    vec![
        Box::new(Tasks),
        Box::new(Chat),
        Box::new(NeedsYou),
        Box::new(Settings),
    ]
}
