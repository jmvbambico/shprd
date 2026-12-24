//! The frame: a tab bar, the link's banner, and the selected panel.
//!
//! The app owns nothing but the view model and the tab index; every word on
//! screen comes from [`crate::view::View`], so a test can draw a whole screen
//! from a fixture without a service.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Paragraph, Tabs};
use shprd_api::dto::Action;

use crate::chat::ChatState;
use crate::panels::{Panel, registry};
use crate::settings::SettingsState;
use crate::view::View;

/// The TUI's state.
pub struct App {
    panels: Vec<Box<dyn Panel>>,
    /// Index of the shown panel.
    pub selected: usize,
    /// What the panels draw from.
    pub view: View,
    /// The chat panel's conversation.
    pub chat: ChatState,
    /// The settings panel's state.
    pub settings: SettingsState,
    /// Set when the person quits.
    pub quit: bool,
    /// The footer's line: what the last key did, or why the service refused it.
    pub message: Option<String>,
    /// Actions posted and not yet answered: a repeated key does not post twice.
    pending: std::collections::HashSet<String>,
    /// Set when the person asked for a fresh board; the caller clears it.
    pub refresh: bool,
}

/// The views the command line can open, in tab order.
pub const VIEWS: [&str; 4] = ["tasks", "chat", "asks", "settings"];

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
            view: View::default(),
            chat: ChatState::default(),
            settings: SettingsState::default(),
            quit: false,
            message: None,
            pending: std::collections::HashSet::new(),
            refresh: false,
        }
    }

    /// The panel titles, in tab order.
    pub fn titles(&self) -> Vec<&'static str> {
        self.panels.iter().map(|p| p.title()).collect()
    }

    /// Whether the chat panel is the shown one.
    pub fn on_chat(&self) -> bool {
        self.panels[self.selected].title() == "Chat"
    }

    /// Whether the settings panel is the shown one.
    pub fn on_settings(&self) -> bool {
        self.panels[self.selected].title() == "Settings"
    }

    /// Moves to the next panel, wrapping.
    pub fn next(&mut self) {
        self.selected = (self.selected + 1) % self.panels.len();
    }

    /// Moves to the previous panel, wrapping.
    pub fn prev(&mut self) {
        self.selected = (self.selected + self.panels.len() - 1) % self.panels.len();
    }

    /// Opens the panel named by a command-line view (`tasks`, `chat`, `asks`
    /// or `settings`); any other name is an error that lists the valid ones.
    pub fn select_view(&mut self, name: &str) -> Result<(), String> {
        let index = VIEWS
            .iter()
            .position(|v| *v == name)
            .ok_or_else(|| format!("unknown view `{name}`; use one of: {}", VIEWS.join(", ")))?;
        self.select(index);
        Ok(())
    }

    /// Moves to the panel at `index`, when there is one.
    pub fn select(&mut self, index: usize) {
        if index < self.panels.len() {
            self.selected = index;
        }
    }

    /// Handles one key: the shown panel first, then the app's own keys.
    ///
    /// Answers the action the key posts, if any, for the caller to send.
    pub fn key(&mut self, key: KeyEvent) -> Option<(String, Action)> {
        let keyed = self.panels[self.selected].key(key, &self.view);
        if keyed.note.is_some() {
            self.message = keyed.note;
        }
        if keyed.handled {
            if let Some((what, _)) = &keyed.action {
                if !self.pending.insert(what.clone()) {
                    self.message = Some(format!("{what}: still waiting for the answer"));
                    return None;
                }
                self.message = Some(format!("{what}…"));
            }
            return keyed.action;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Tab | KeyCode::Right => self.next(),
            KeyCode::BackTab | KeyCode::Left => self.prev(),
            KeyCode::Char('r') => self.refresh = true,
            KeyCode::Char(c @ '1'..='9') => self.select(usize::from(c as u8 - b'1')),
            _ => {}
        }
        None
    }

    /// Notes how a posted action ended.
    pub fn acted(&mut self, what: &str, result: Result<(), String>) {
        self.pending.remove(what);
        self.message = Some(match result {
            Ok(()) => format!("{what}: done"),
            Err(reason) => format!("{what}: {reason}"),
        });
    }

    /// Draws the whole frame: the tabs, the banner when the service is away, and
    /// the panel.
    pub fn render(&self, frame: &mut Frame) {
        let [bar, banner, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(if self.view.link.is_live() { 0 } else { 1 }),
            Constraint::Min(0),
            Constraint::Length(u16::from(self.message.is_some())),
        ])
        .areas(frame.area());
        frame.render_widget(
            Tabs::new(self.titles())
                .select(self.selected)
                .highlight_style(Style::default().add_modifier(Modifier::REVERSED)),
            bar,
        );
        if let Some(notice) = self.view.link.notice(self.view.now_ms) {
            let style = match self.view.link {
                crate::view::Link::Away { .. } => Style::default().fg(Color::Red),
                _ => Style::default().fg(Color::Yellow),
            };
            frame.render_widget(Paragraph::new(notice).style(style), banner);
        }
        if self.on_chat() {
            self.chat.render(frame, body, &self.view);
        } else if self.on_settings() {
            self.settings.render(frame, body);
        } else {
            self.panels[self.selected].render(frame, body, &self.view);
        }
        if let Some(message) = &self.message {
            frame.render_widget(
                Paragraph::new(message.clone()).style(Style::default().fg(Color::Yellow)),
                footer,
            );
        }
    }
}
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::view::Link;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use shprd_api::dto::SnapshotDto;

    fn dump(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal.draw(|f| app.render(f)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    fn board() -> SnapshotDto {
        serde_json::from_str(include_str!("../tests/fixtures/board.json")).expect("the fixture")
    }

    #[test]
    fn views_open_the_matching_panel() {
        let mut app = App::new();
        for (i, v) in VIEWS.iter().enumerate() {
            app.select_view(v).unwrap();
            assert_eq!(app.selected, i);
        }
        assert!(app.on_settings());
        assert!(app.select_view("nope").is_err());
    }

    #[test]
    fn renders_tabs_and_first_panel() {
        let mut app = App::new();
        app.view.link = Link::Away {
            reason: "no shprd service is running".into(),
            since_ms: 0,
        };
        app.view.now_ms = 3_000;
        let text = dump(&app);
        for title in ["Tasks", "Chat", "Needs you", "Settings"] {
            assert!(text.contains(title), "{title} missing");
        }
        assert!(text.contains("service away"), "{text}");
        assert!(text.contains("no shprd service is running"), "{text}");
    }

    #[test]
    fn the_tasks_panel_draws_the_board_by_its_words() {
        let mut app = App::new();
        let mut model = crate::view::ViewModel::new();
        model.snapshot(board(), 1_000);
        app.view = model.view().clone();
        let text = dump(&app);
        for part in [
            "Needs you",
            "T3",
            "the count badge overflows its row at ten",
            "Working",
            "T1",
            "Ready",
            "Done",
        ] {
            assert!(text.contains(part), "{part} missing from:\n{text}");
        }
        assert!(!text.contains("T7"), "a dropped task is not drawn");
        assert!(!text.contains("service away"));
    }

    #[test]
    fn every_panel_renders_and_the_tabs_wrap() {
        let mut app = App::new();
        let mut model = crate::view::ViewModel::new();
        model.snapshot(board(), 1_000);
        app.view = model.view().clone();
        for _ in 0..app.titles().len() {
            let text = dump(&app);
            assert!(!text.is_empty(), "panel {} drew nothing", app.selected);
            app.next();
        }
        assert_eq!(app.selected, 0);
        app.prev();
        assert_eq!(app.selected, 3);
        app.select(1);
        assert_eq!(app.selected, 1);
        assert!(dump(&app).contains("coordinator"));
        app.select(9);
        assert_eq!(app.selected, 1, "an index out of range changes nothing");
    }

    #[test]
    fn the_asks_panel_names_what_waits_on_the_person() {
        let mut app = App::new();
        let mut model = crate::view::ViewModel::new();
        model.snapshot(board(), 1_000);
        app.view = model.view().clone();
        app.select(2);
        let text = dump(&app);
        assert!(text.contains("May I run cargo test?"), "{text}");
        assert!(text.contains("allow / deny"), "{text}");
        assert!(
            text.contains("the count badge overflows its row at ten"),
            "{text}"
        );
    }

    fn needs_you_text(snapshot: SnapshotDto, protected: Option<&str>) -> String {
        let mut model = crate::view::ViewModel::new();
        model.snapshot(snapshot, 1_000);
        if let Some(path) = protected {
            model.changes(&shprd_api::dto::TaskChangesDto {
                task: "T2".into(),
                base: "integration/m1".into(),
                branch: "shprd/T2".into(),
                merge_base: "abc".into(),
                commit_count: 1,
                commits: vec![],
                files: vec![],
                added: 1,
                deleted: 0,
                protected: vec![path.into()],
            });
        }
        let mut app = App::new();
        app.view = model.view().clone();
        app.select(2);
        dump(&app)
    }

    #[test]
    fn needs_you_lists_asks_and_accept_and_flags_a_protected_path() {
        let text = needs_you_text(board(), Some("AGENTS.md"));
        for part in [
            "Needs you",
            "permission: May I run cargo test?",
            "allow / deny",
            "Accept: Tab strip",
            "Touches protected paths: AGENTS.md",
        ] {
            assert!(text.contains(part), "{part} missing from:\n{text}");
        }
        let plain = needs_you_text(board(), None);
        assert!(plain.contains("Accept: Tab strip"), "{plain}");
        assert!(!plain.contains("protected"), "{plain}");
    }

    #[test]
    fn needs_you_leaves_out_what_is_not_the_persons() {
        let mut snapshot = board();
        for task in &mut snapshot.tasks {
            task.derived.for_you = false;
        }
        for need in &mut snapshot.needs {
            need.for_you = false;
        }
        snapshot.asks.clear();
        let text = needs_you_text(snapshot, Some("AGENTS.md"));
        assert!(text.contains("nothing is waiting for you"), "{text}");
        assert!(!text.contains("Accept"), "{text}");
        assert!(!text.contains("count badge"), "{text}");
        assert!(!text.contains("protected"), "{text}");
    }

    #[test]
    fn needs_you_draws_the_services_list_not_the_local_predicates() {
        use shprd_api::dto::{NeedsYouDto, NeedsYouItemDto, NeedsYouKindDto};
        let mut snapshot = board();
        // The service lists one run-wide card; the local predicates would also
        // draw the board's own needs, asks and accepts.
        snapshot.needs_you = Some(NeedsYouDto {
            count: 1,
            items: vec![NeedsYouItemDto {
                kind: NeedsYouKindDto::RunWide,
                task: None,
                key: "k1".to_owned(),
                text: "the service's only row".to_owned(),
            }],
        });
        let text = needs_you_text(snapshot, None);
        assert!(text.contains("the service's only row"), "{text}");
        assert!(!text.contains("Accept: Tab strip"), "{text}");
        assert!(!text.contains("May I run cargo test?"), "{text}");
    }

    #[test]
    fn a_board_with_nothing_on_it_says_what_to_do() {
        let mut app = App::new();
        let mut model = crate::view::ViewModel::new();
        model.snapshot(
            SnapshotDto {
                seq: 0,
                version: None,
                run: None,
                last_tick: None,
                layout_updated: None,
                hint: Some("no tasks yet: say what you want in the chat".to_owned()),
                tasks: vec![],
                agents: vec![],
                needs: vec![],
                asks: vec![],
                needs_you: None,
                finished: false,
                paused: false,
                run_end: None,
                integration_pr: None,
                release_flow: None,
                spaces: vec![],
                live_agents: vec![],
                role_titles: Default::default(),
            },
            1_000,
        );
        app.view = model.view().clone();
        assert!(dump(&app).contains("no tasks yet: say what you want in the chat"));
    }
}
