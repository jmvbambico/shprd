//! The frame: a tab bar over the selected panel, and the key handling.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::widgets::Tabs;

use crate::panels::{Model, Panel, registry};

/// The TUI's state.
pub struct App {
    panels: Vec<Box<dyn Panel>>,
    /// Index of the shown panel.
    pub selected: usize,
    /// What the panels draw from.
    pub model: Model,
    /// Set when the person quits.
    pub quit: bool,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    /// A fresh app on the first panel.
    pub fn new() -> Self {
        Self {
            panels: registry(),
            selected: 0,
            model: Model::default(),
            quit: false,
        }
    }

    /// The panel titles, in tab order.
    pub fn titles(&self) -> Vec<&'static str> {
        self.panels.iter().map(|p| p.title()).collect()
    }

    /// Moves to the next panel, wrapping.
    pub fn next(&mut self) {
        self.selected = (self.selected + 1) % self.panels.len();
    }

    /// Moves to the previous panel, wrapping.
    pub fn prev(&mut self) {
        self.selected = (self.selected + self.panels.len() - 1) % self.panels.len();
    }

    /// Draws the whole frame.
    pub fn render(&self, frame: &mut Frame) {
        let [bar, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(frame.area());
        frame.render_widget(Tabs::new(self.titles()).select(self.selected), bar);
        self.panels[self.selected].render(frame, body, &self.model);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn dump(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(60, 8)).unwrap();
        terminal.draw(|f| app.render(f)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    #[test]
    fn renders_tabs_and_first_panel() {
        let mut app = App::new();
        app.model.error = Some("no shprd service is running".into());
        let text = dump(&app);
        for title in ["Tasks", "Chat", "Asks", "Settings"] {
            assert!(text.contains(title), "{title} missing");
        }
        assert!(text.contains("no shprd service is running"));
    }

    #[test]
    fn every_panel_renders() {
        let mut app = App::new();
        for _ in 0..app.titles().len() {
            assert!(dump(&app).contains("not built yet"));
            app.next();
        }
        assert_eq!(app.selected, 0);
        app.prev();
        assert_eq!(app.selected, 3);
    }
}
