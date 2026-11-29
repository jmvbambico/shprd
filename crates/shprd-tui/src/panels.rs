//! The panel registry: one stub per panel.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Borders, Paragraph};
use shprd_api::dto::SnapshotDto;

/// What a panel is drawn from.
#[derive(Debug, Default)]
pub struct Model {
    /// The last board the service gave, if any.
    pub snapshot: Option<SnapshotDto>,
    /// The connection problem to show, if any.
    pub error: Option<String>,
}

/// One screen of the TUI.
pub trait Panel {
    /// The tab title.
    fn title(&self) -> &'static str;
    /// Draws the panel into `area`.
    fn render(&self, frame: &mut Frame, area: Rect, model: &Model);
}

/// A panel that only says what it will hold.
struct Stub {
    title: &'static str,
    note: &'static str,
    count: fn(&SnapshotDto) -> Option<usize>,
}

impl Panel for Stub {
    fn title(&self) -> &'static str {
        self.title
    }

    fn render(&self, frame: &mut Frame, area: Rect, model: &Model) {
        let live = match (&model.snapshot, &model.error) {
            (Some(snap), _) => match (self.count)(snap) {
                Some(n) => format!("{n} on the board"),
                None => "connected".to_owned(),
            },
            (None, Some(err)) => err.clone(),
            (None, None) => "connecting…".to_owned(),
        };
        let text = format!("{}\n\n{live}", self.note);
        frame.render_widget(
            Paragraph::new(text).block(Block::default().borders(Borders::ALL).title(self.title)),
            area,
        );
    }
}

/// The registry: tasks, chat, asks, settings, in tab order.
pub fn registry() -> Vec<Box<dyn Panel>> {
    vec![
        Box::new(Stub {
            title: "Tasks",
            note: "Tasks panel (not built yet)",
            count: |s| Some(s.tasks.len()),
        }),
        Box::new(Stub {
            title: "Chat",
            note: "Chat panel (not built yet)",
            count: |_| None,
        }),
        Box::new(Stub {
            title: "Asks",
            note: "Asks panel (not built yet)",
            count: |s| Some(s.asks.len()),
        }),
        Box::new(Stub {
            title: "Settings",
            note: "Settings panel (not built yet)",
            count: |_| None,
        }),
    ]
}
