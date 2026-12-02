//! The Tasks and Graph panel: one panel, two views of the same board, like the
//! desktop's (`mods/shprd-tasks`).
//!
//! The *Tasks* view lists every live task under a heading — *For you* first
//! (what needs the person, then what is ready for them), then each word in the
//! fold's order. The *Graph* view draws the same tasks as a layered tree, one
//! block per phase, a task hanging under its last dependency. Both read only
//! [`View`], so the words and the colours are the fold's; the keys post the
//! service's existing `/api/action` kinds and nothing else.
//!
//! The grouping and the tree are pure functions of the view ([`sections`],
//! [`graph_rows`]), so every rule is tested against a fixture; the panel itself
//! only keeps what the person is doing (the view, the filter, the selection).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use shprd_api::dto::{Action, DerivedStatusDto};

use crate::panels::{ID_MAX, Keyed, Panel, color};
use crate::view::{Link, TaskRow, View, cut, glyph, word};

/// Why a task the person dropped from the terminal was dropped.
const DROP_REASON: &str = "dropped from the terminal";

/// The two views of the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Grouped rows, *For you* first.
    List,
    /// The layered tree, one block per phase.
    Graph,
}

/// One heading of the list and the rows under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section<'a> {
    /// The heading.
    pub label: String,
    /// The rows, in the order a person walks them.
    pub rows: Vec<&'a TaskRow>,
}

/// One line of the Graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphRow<'a> {
    /// A phase's heading, with how many of its tasks are done.
    Phase {
        /// The phase's name, upper case.
        name: String,
        /// Tasks done in it.
        done: usize,
        /// Tasks in it.
        total: usize,
    },
    /// A task, with the guide lines before its id.
    Task {
        /// The task.
        row: &'a TaskRow,
        /// The `│ ├─ └─` text of its ancestors.
        guide: String,
        /// The word at the right: its status, or what holds it back.
        words: String,
    },
}

/// Whether a row answers the filter: every word of it appears in the id, the
/// title, the status word or the second line, whatever the case.
fn found(row: &TaskRow, filter: &str) -> bool {
    let hay = format!("{} {} {} {}", row.id, row.title, row.word, row.line).to_lowercase();
    filter
        .split_whitespace()
        .all(|part| hay.contains(&part.to_lowercase()))
}

/// Every live row the filter keeps, in the fold's order.
fn kept<'a>(view: &'a View, filter: &str) -> Vec<&'a TaskRow> {
    view.groups
        .iter()
        .flat_map(|group| group.tasks.iter())
        .filter(|row| found(row, filter))
        .collect()
}

/// The list's headings: *For you* first, then *With the coordinator*, then each
/// word of the fold, empty ones left out.
pub fn sections<'a>(view: &'a View, filter: &str) -> Vec<Section<'a>> {
    let rows = kept(view, filter);
    let mine = |row: &&TaskRow| {
        row.for_you
            && matches!(
                row.status,
                DerivedStatusDto::NeedsYou | DerivedStatusDto::Ready
            )
    };
    let mut out = Vec::new();
    let mut you: Vec<&TaskRow> = rows
        .iter()
        .copied()
        .filter(|row| mine(row) && row.status == DerivedStatusDto::NeedsYou)
        .collect();
    you.extend(
        rows.iter()
            .copied()
            .filter(|row| mine(row) && row.status == DerivedStatusDto::Ready),
    );
    if !you.is_empty() {
        out.push(Section {
            label: "For you".to_owned(),
            rows: you,
        });
    }
    let theirs: Vec<&TaskRow> = rows
        .iter()
        .copied()
        .filter(|row| row.status == DerivedStatusDto::NeedsYou && !row.for_you)
        .collect();
    if !theirs.is_empty() {
        out.push(Section {
            label: "With the coordinator".to_owned(),
            rows: theirs,
        });
    }
    for status in crate::view::ORDER {
        if status == DerivedStatusDto::NeedsYou {
            continue;
        }
        let list: Vec<&TaskRow> = rows
            .iter()
            .copied()
            .filter(|row| row.status == status && !mine(row))
            .collect();
        if !list.is_empty() {
            out.push(Section {
                label: word(status).to_owned(),
                rows: list,
            });
        }
    }
    out
}

/// A task id's sort key: its letters, then its number (`T2` before `T10`).
fn id_key(id: &str) -> (String, u64, String) {
    let at = id.find(|c: char| c.is_ascii_digit()).unwrap_or(id.len());
    let (letters, rest) = id.split_at(at);
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (
        letters.to_owned(),
        digits.parse().unwrap_or(0),
        id.to_owned(),
    )
}

/// The Graph's lines: each phase a block, a task under its last dependency in
/// the same phase, and at the right what holds a waiting task back.
pub fn graph_rows<'a>(view: &'a View, filter: &str) -> Vec<GraphRow<'a>> {
    let mut rows = kept(view, filter);
    rows.sort_by_key(|row| id_key(&row.id));
    let all: Vec<&TaskRow> = view
        .groups
        .iter()
        .flat_map(|group| group.tasks.iter())
        .collect();
    let mut phases: Vec<(String, Vec<&TaskRow>)> = Vec::new();
    for row in &rows {
        let name = row.phase.clone().unwrap_or_else(|| "Tasks".to_owned());
        match phases.iter_mut().find(|(known, _)| *known == name) {
            Some((_, list)) => list.push(row),
            None => phases.push((name, vec![row])),
        }
    }
    let mut out = Vec::new();
    for (name, tasks) in &phases {
        let in_phase: std::collections::HashSet<&str> =
            tasks.iter().map(|t| t.id.as_str()).collect();
        // Each task's parent, found once for the phase.
        let parents: std::collections::HashMap<&str, String> = tasks
            .iter()
            .filter_map(|row| {
                row.deps
                    .iter()
                    .rev()
                    .find(|dep| in_phase.contains(dep.as_str()))
                    .map(|dep| (row.id.as_str(), dep.clone()))
            })
            .collect();
        let parent_of = |row: &TaskRow| -> Option<String> { parents.get(row.id.as_str()).cloned() };
        out.push(GraphRow::Phase {
            name: name.to_uppercase(),
            done: tasks
                .iter()
                .filter(|t| t.status == DerivedStatusDto::Done)
                .count(),
            total: tasks.len(),
        });
        let roots: Vec<&TaskRow> = tasks
            .iter()
            .copied()
            .filter(|t| parent_of(t).is_none())
            .collect();
        for root in roots {
            walk(root, "", true, true, tasks, &all, &parent_of, &mut out);
        }
    }
    out
}

/// Draws `row` and then its children, depth first.
#[allow(clippy::too_many_arguments)]
fn walk<'a>(
    row: &'a TaskRow,
    prefix: &str,
    last: bool,
    top: bool,
    tasks: &[&'a TaskRow],
    all: &[&TaskRow],
    parent_of: &dyn Fn(&TaskRow) -> Option<String>,
    out: &mut Vec<GraphRow<'a>>,
) {
    let open: Vec<&str> = row
        .deps
        .iter()
        .filter(|dep| {
            all.iter()
                .any(|t| &t.id == *dep && t.status != DerivedStatusDto::Done)
        })
        .map(String::as_str)
        .collect();
    let words = match row.status {
        DerivedStatusDto::Queued | DerivedStatusDto::ToDo if !open.is_empty() => {
            format!("waits {}", open.join(" "))
        }
        DerivedStatusDto::NeedsYou => row.line.clone(),
        status => word(status).to_lowercase(),
    };
    out.push(GraphRow::Task {
        row,
        guide: if top {
            String::new()
        } else {
            format!("{prefix}{}", if last { "└─ " } else { "├─ " })
        },
        words,
    });
    let next = if top {
        String::new()
    } else {
        format!("{prefix}{}", if last { "   " } else { "│  " })
    };
    let kids: Vec<&TaskRow> = tasks
        .iter()
        .copied()
        .filter(|t| parent_of(t).as_deref() == Some(row.id.as_str()))
        .collect();
    let count = kids.len();
    for (at, kid) in kids.into_iter().enumerate() {
        walk(
            kid,
            &next,
            at + 1 == count,
            false,
            tasks,
            all,
            parent_of,
            out,
        );
    }
}

/// The least time between the two presses of a confirmed key.
const REPEAT_GUARD: std::time::Duration = std::time::Duration::from_millis(300);

/// The panel: the view, the filter and the selection are the person's.
pub struct TasksPanel {
    mode: Mode,
    filter: String,
    editing: bool,
    selected: Option<String>,
    open: Option<String>,
    /// A key awaiting its second press: the letter and the task it was on.
    confirm: Option<(char, String, std::time::Instant)>,
    /// How long after the first press the second one counts: a held key
    /// repeats faster than a person decides.
    guard: std::time::Duration,
    /// The row first shown with no cursor of the person's: keys keep acting on
    /// it when a refresh puts another task on top.
    pinned: std::cell::RefCell<Option<String>>,
}

impl Default for TasksPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl TasksPanel {
    /// The panel on its list, nothing filtered, nothing open.
    pub fn new() -> Self {
        Self {
            mode: Mode::List,
            filter: String::new(),
            editing: false,
            selected: None,
            open: None,
            confirm: None,
            guard: REPEAT_GUARD,
            pinned: std::cell::RefCell::new(None),
        }
    }

    /// The view shown.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The filter text.
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// The task ids in the order the keys walk them.
    fn ids(&self, view: &View) -> Vec<String> {
        match self.mode {
            Mode::List => sections(view, &self.filter)
                .iter()
                .flat_map(|s| s.rows.iter().map(|r| r.id.clone()))
                .collect(),
            Mode::Graph => graph_rows(view, &self.filter)
                .iter()
                .filter_map(|r| match r {
                    GraphRow::Task { row, .. } => Some(row.id.clone()),
                    GraphRow::Phase { .. } => None,
                })
                .collect(),
        }
    }

    /// The id the cursor is on: the chosen one while it is still listed, else
    /// the first.
    fn cursor(&self, view: &View) -> Option<String> {
        let ids = self.ids(view);
        match &self.selected {
            Some(id) if ids.contains(id) => Some(id.clone()),
            _ => match &*self.pinned.borrow() {
                Some(id) if ids.contains(id) => Some(id.clone()),
                _ => ids.first().cloned(),
            },
        }
    }

    /// Moves the cursor by `by` rows, stopping at either end.
    fn step(&mut self, view: &View, by: isize) {
        let ids = self.ids(view);
        if ids.is_empty() {
            return;
        }
        let at = self
            .cursor(view)
            .and_then(|id| ids.iter().position(|i| *i == id))
            .unwrap_or(0);
        let to = at.saturating_add_signed(by).min(ids.len() - 1);
        self.selected = Some(ids[to].clone());
    }

    /// The row the keys act on: the open task, else the cursor's.
    fn target<'a>(&self, view: &'a View) -> Option<&'a TaskRow> {
        let id = self.open.clone().or_else(|| self.cursor(view))?;
        view.groups
            .iter()
            .flat_map(|group| group.tasks.iter())
            .find(|row| row.id == id)
    }

    fn edit_key(&mut self, key: KeyEvent) -> Keyed {
        match key.code {
            KeyCode::Esc => {
                self.filter.clear();
                self.editing = false;
            }
            KeyCode::Enter => self.editing = false,
            KeyCode::Backspace => {
                self.filter.pop();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.filter.push(c);
            }
            _ => {}
        }
        Keyed::handled()
    }
}

/// The action a letter posts for `row`, with the word the footer reports it by.
fn action_for(letter: char, row: &TaskRow) -> Option<(String, Action)> {
    let task = row.id.clone();
    let (what, action) = match letter {
        's' => ("start", Action::TaskStart { task: task.clone() }),
        'x' => ("stop", Action::TaskStop { task: task.clone() }),
        't' => ("retry", Action::TaskRetry { task: task.clone() }),
        'o' => ("reopen", Action::TaskReopen { task: task.clone() }),
        'a' => ("accept", Action::TaskAccept { task: task.clone() }),
        _ => return None,
    };
    Some((format!("{what} {task}"), action))
}

impl Panel for TasksPanel {
    fn title(&self) -> &'static str {
        "Tasks"
    }

    fn key(&mut self, key: KeyEvent, view: &View) -> Keyed {
        if self.editing {
            return self.edit_key(key);
        }
        let KeyCode::Char(c) = key.code else {
            return match key.code {
                KeyCode::Down => {
                    self.step(view, 1);
                    Keyed::handled()
                }
                KeyCode::Up => {
                    self.step(view, -1);
                    Keyed::handled()
                }
                KeyCode::Enter if self.open.is_none() => {
                    self.open = self.cursor(view);
                    Keyed::handled()
                }
                KeyCode::Esc if self.confirm.take().is_some() => Keyed::note("cancelled"),
                KeyCode::Esc if self.open.is_some() => {
                    self.open = None;
                    Keyed::handled()
                }
                KeyCode::Esc if !self.filter.is_empty() => {
                    self.filter.clear();
                    Keyed::handled()
                }
                _ => Keyed::default(),
            };
        };
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return Keyed::default();
        }
        // Any key but the second press of the same letter calls it off.
        let confirming = self.confirm.take();
        match c {
            'j' => self.step(view, 1),
            'k' => self.step(view, -1),
            '/' if self.open.is_none() => self.editing = true,
            'g' => {
                self.open = None;
                self.mode = match self.mode {
                    Mode::List => Mode::Graph,
                    Mode::Graph => Mode::List,
                };
            }
            letter => {
                let Some(row) = self.target(view) else {
                    return Keyed::default();
                };
                // Accept, stop and drop cannot be undone: the same key twice.
                if matches!(letter, 'a' | 'x' | 'd' | 's' | 't' | 'o') {
                    let armed = confirming
                        .as_ref()
                        .filter(|(l, id, _)| *l == letter && *id == row.id);
                    // A key held down repeats at once: that is not a second
                    // press. It keeps the first one armed and does nothing.
                    if let Some((_, _, at)) = armed
                        && at.elapsed() < self.guard
                    {
                        self.confirm = confirming;
                        return Keyed::handled();
                    }
                    if armed.is_none() {
                        let id = row.id.clone();
                        let word = match letter {
                            'a' => "accept",
                            'x' => "stop",
                            's' => "start",
                            't' => "retry",
                            'o' => "reopen",
                            _ => "drop",
                        };
                        self.confirm = Some((letter, id.clone(), std::time::Instant::now()));
                        // An accept that touches protected paths says so where
                        // the person confirms it, not only on the card.
                        let flag = (letter == 'a')
                            .then(|| view.protected.get(&id))
                            .flatten()
                            .map(|paths| {
                                format!(" (Touches protected paths: {})", paths.join(", "))
                            })
                            .unwrap_or_default();
                        return Keyed::note(format!("press {letter} again to {word} {id}{flag}"));
                    }
                }
                if letter == 'd' {
                    let task = row.id.clone();
                    return Keyed::act(
                        format!("drop {task}"),
                        Action::TaskDrop {
                            task,
                            reason: DROP_REASON.to_owned(),
                        },
                    );
                }
                return match action_for(letter, row) {
                    Some((what, action)) => Keyed::act(what, action),
                    None => Keyed::default(),
                };
            }
        }
        Keyed::handled()
    }

    fn render(&self, frame: &mut Frame, area: Rect, view: &View) {
        let block = Block::default().borders(Borders::ALL).title("Tasks");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(inner);
        frame.render_widget(Paragraph::new(self.header(view)), head);
        if self.selected.is_none() {
            let pin = self.cursor(view);
            *self.pinned.borrow_mut() = pin;
        }
        let lines = match &self.open {
            Some(id) => self.detail(view, id),
            None => match self.mode {
                Mode::List => self.list(view, usize::from(body.width)),
                Mode::Graph => self.graph(view, usize::from(body.width)),
            },
        };
        // The offset counts screen rows, not lines: a line that wraps is more
        // than one, and the selected one must stay on screen.
        let wide = usize::from(body.width).max(1);
        let rows = |l: &Line<'_>| l.width().div_ceil(wide).max(1);
        let selected = lines.iter().position(|(_, on)| *on).unwrap_or(0);
        let at = lines
            .iter()
            .take(selected)
            .map(|(l, _)| rows(l))
            .sum::<usize>();
        let height = usize::from(body.height).max(1);
        let offset = at.saturating_sub(height.saturating_sub(2));
        let lines: Vec<Line<'static>> = lines.into_iter().map(|(line, _)| line).collect();
        frame.render_widget(
            Paragraph::new(lines)
                .scroll((u16::try_from(offset).unwrap_or(u16::MAX), 0))
                .wrap(Wrap { trim: false }),
            body,
        );
        frame.render_widget(
            Paragraph::new(Span::styled(
                self.hints(),
                Style::default().fg(Color::DarkGray),
            )),
            foot,
        );
    }
}

impl TasksPanel {
    /// The first line: which view, the filter, and what needs the person.
    fn header(&self, view: &View) -> Line<'static> {
        let on = Style::default().add_modifier(Modifier::REVERSED);
        let (tasks, graph) = match self.mode {
            Mode::List => (on, Style::default()),
            Mode::Graph => (Style::default(), on),
        };
        let mut spans = vec![
            Span::styled(" Tasks ", tasks),
            Span::raw(" "),
            Span::styled(" Graph ", graph),
            Span::raw("  "),
        ];
        if self.editing {
            spans.push(Span::styled(
                format!("/{}_", self.filter),
                Style::default().fg(Color::Yellow),
            ));
        } else if !self.filter.is_empty() {
            spans.push(Span::styled(
                format!("/{}", self.filter),
                Style::default().fg(Color::Yellow),
            ));
        } else {
            spans.push(Span::styled(
                format!(
                    "{} need you · {} ready",
                    view.counts.needs, view.counts.ready
                ),
                Style::default().fg(Color::DarkGray),
            ));
        }
        Line::from(spans)
    }

    /// The footer's key hints for what is on screen.
    fn hints(&self) -> String {
        if self.editing {
            "type to filter · enter keeps it · esc clears".to_owned()
        } else if self.open.is_some() {
            "esc back · s start · x stop · t retry · o reopen · a accept · d drop".to_owned()
        } else {
            "j/k move · enter open · / filter · g graph/tasks · s x t o a d act".to_owned()
        }
    }

    /// What an empty body says.
    fn nothing(&self, view: &View) -> Vec<(Line<'static>, bool)> {
        let text = if !self.filter.is_empty() {
            format!("nothing matches “{}”", self.filter)
        } else if !matches!(view.link, Link::Live) {
            "no board yet".to_owned()
        } else {
            view.hint
                .clone()
                .unwrap_or_else(|| "nothing on the board yet".to_owned())
        };
        vec![(Line::from(text), false)]
    }

    /// The list: a heading per section, a row per task, the cursor marked.
    fn list(&self, view: &View, width: usize) -> Vec<(Line<'static>, bool)> {
        let sections = sections(view, &self.filter);
        if sections.is_empty() {
            return self.nothing(view);
        }
        let cursor = self.cursor(view);
        let mut lines = Vec::new();
        for section in &sections {
            lines.push((
                Line::from(vec![
                    Span::styled(
                        section.label.clone(),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(" · {}", section.rows.len()),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]),
                false,
            ));
            for row in &section.rows {
                let on = cursor.as_deref() == Some(row.id.as_str());
                lines.push((task_line(row, on, width), on));
            }
            lines.push((Line::default(), false));
        }
        if self.filter.is_empty()
            && let Some(tick) = &view.last_tick
            && let Some(first) = tick.failed.first()
        {
            lines.push((
                Line::from(Span::styled(
                    format!(
                        "last pass failed: {} {}: {}",
                        first.task, first.step, first.error
                    ),
                    Style::default().fg(Color::Red),
                )),
                false,
            ));
        }
        lines
    }

    /// The Graph: a phase heading, then its tree.
    fn graph(&self, view: &View, width: usize) -> Vec<(Line<'static>, bool)> {
        let rows = graph_rows(view, &self.filter);
        if rows.is_empty() {
            return self.nothing(view);
        }
        let cursor = self.cursor(view);
        let mut lines = Vec::new();
        for row in rows {
            match row {
                GraphRow::Phase { name, done, total } => lines.push((
                    Line::from(vec![
                        Span::styled(name, Style::default().add_modifier(Modifier::BOLD)),
                        Span::styled(
                            format!(" · {done}/{total} done"),
                            Style::default().fg(Color::DarkGray),
                        ),
                    ]),
                    false,
                )),
                GraphRow::Task { row, guide, words } => {
                    let on = cursor.as_deref() == Some(row.id.as_str());
                    let hue = color(row.tone);
                    let left = format!(
                        "{guide}{} {} {}",
                        row.glyph,
                        cut(&row.id, ID_MAX),
                        row.title
                    );
                    let pad =
                        width.saturating_sub(left.chars().count() + words.chars().count() + 1);
                    let waits = words.starts_with("waits");
                    let style = |s: Style| {
                        if on {
                            s.add_modifier(Modifier::REVERSED)
                        } else {
                            s
                        }
                    };
                    lines.push((
                        Line::from(vec![
                            Span::styled(guide, style(Style::default().fg(Color::DarkGray))),
                            Span::styled(
                                format!("{} ", row.glyph),
                                style(Style::default().fg(hue)),
                            ),
                            Span::styled(
                                format!("{} ", cut(&row.id, ID_MAX)),
                                style(Style::default().fg(Color::DarkGray)),
                            ),
                            Span::styled(row.title.clone(), style(Style::default())),
                            Span::styled(" ".repeat(pad + 1), style(Style::default())),
                            Span::styled(
                                words,
                                style(Style::default().fg(if waits {
                                    Color::DarkGray
                                } else {
                                    hue
                                })),
                            ),
                        ]),
                        on,
                    ));
                }
            }
        }
        lines
    }

    /// One open task: what the board knows of it.
    fn detail(&self, view: &View, id: &str) -> Vec<(Line<'static>, bool)> {
        let Some(row) = view
            .groups
            .iter()
            .flat_map(|group| group.tasks.iter())
            .find(|row| row.id == id)
        else {
            return vec![(Line::from(format!("{id} is no longer on the board")), false)];
        };
        let hue = color(row.tone);
        let dim = Style::default().fg(Color::DarkGray);
        let mut lines = vec![
            Line::from(vec![
                Span::styled(format!("{} ", row.glyph), Style::default().fg(hue)),
                Span::styled(
                    format!("{} {}", row.id, row.title),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled(row.word.to_owned(), Style::default().fg(hue)),
                Span::styled(format!(" · {}", row.line), dim),
            ]),
        ];
        if let Some(progress) = row.progress {
            lines.push(Line::from(Span::styled(
                format!("progress {progress}%"),
                dim,
            )));
        }
        if !row.deps.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("after {}", row.deps.join(" ")),
                dim,
            )));
        }
        for (label, list) in [("scope", &row.scope), ("must be true", &row.acceptance)] {
            if !list.is_empty() {
                lines.push(Line::default());
                lines.push(Line::from(Span::styled(
                    label.to_owned(),
                    Style::default().add_modifier(Modifier::BOLD),
                )));
                lines.extend(list.iter().map(|item| Line::from(format!("  {item}"))));
            }
        }
        lines.into_iter().map(|line| (line, false)).collect()
    }
}

/// One task's row in the list.
fn task_line(row: &TaskRow, on: bool, _width: usize) -> Line<'static> {
    let hue = color(row.tone);
    let style = |s: Style| {
        if on {
            s.add_modifier(Modifier::REVERSED)
        } else {
            s
        }
    };
    let mut spans = vec![
        Span::styled(
            format!("{} ", glyph(row.status)),
            style(Style::default().fg(hue)),
        ),
        Span::styled(
            format!("{:<9} ", cut(&row.id, ID_MAX)),
            style(Style::default().fg(Color::DarkGray)),
        ),
        Span::styled(format!("{:<9} ", row.word), style(Style::default().fg(hue))),
        Span::styled(row.line.clone(), style(Style::default())),
    ];
    if let Some(progress) = row.progress {
        spans.push(Span::styled(
            format!(" ({progress}%)"),
            style(Style::default().fg(Color::DarkGray)),
        ));
    }
    Line::from(spans)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::view::{Tone, ViewModel};
    use crossterm::event::KeyEventKind;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use shprd_api::dto::SnapshotDto;

    fn view() -> View {
        let board: SnapshotDto =
            serde_json::from_str(include_str!("../tests/fixtures/board.json")).expect("fixture");
        let mut model = ViewModel::new();
        model.snapshot(board, 1_000);
        model.view().clone()
    }

    fn press(panel: &mut TasksPanel, view: &View, code: KeyCode) -> Keyed {
        panel.key(
            KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Press),
            view,
        )
    }

    /// A panel whose second press counts at once.
    fn quick() -> TasksPanel {
        let mut panel = TasksPanel::new();
        panel.guard = std::time::Duration::ZERO;
        panel
    }

    #[test]
    fn a_repeated_key_is_not_the_second_press() {
        let mut panel = TasksPanel::new();
        let v = view();
        assert!(press(&mut panel, &v, KeyCode::Char('d')).action.is_none());
        // Auto-repeat arrives at once: still waiting, nothing dropped.
        assert!(press(&mut panel, &v, KeyCode::Char('d')).action.is_none());
        panel.guard = std::time::Duration::from_millis(5);
        std::thread::sleep(std::time::Duration::from_millis(15));
        assert!(press(&mut panel, &v, KeyCode::Char('d')).action.is_some());
    }

    #[test]
    fn an_accept_names_the_protected_paths_where_it_is_confirmed() {
        let mut panel = quick();
        let mut v = view();
        press(&mut panel, &v, KeyCode::Char('j'));
        v.protected
            .insert("T2".to_owned(), vec!["AGENTS.md".to_owned()]);
        let first = press(&mut panel, &v, KeyCode::Char('a'));
        let note = first.note.expect("a confirm line");
        assert!(
            note.contains("Touches protected paths: AGENTS.md"),
            "{note}"
        );
    }

    fn typed(panel: &mut TasksPanel, view: &View, text: &str) {
        for c in text.chars() {
            press(panel, view, KeyCode::Char(c));
        }
    }

    /// The panel drawn into a 70x20 test terminal.
    fn draw(panel: &TasksPanel, view: &View) -> Terminal<TestBackend> {
        let mut terminal = Terminal::new(TestBackend::new(70, 20)).unwrap();
        terminal.draw(|f| panel.render(f, f.area(), view)).unwrap();
        terminal
    }

    fn text(terminal: &Terminal<TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .map(|row| row.trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The colour the first cell of `needle` is drawn in.
    fn fg_of(terminal: &Terminal<TestBackend>, needle: &str) -> Color {
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let rows: Vec<String> = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect();
        for (y, row) in rows.iter().enumerate() {
            if let Some(byte) = row.find(needle) {
                let x = row[..byte].chars().count();
                return buffer.content()[y * width + x].fg;
            }
        }
        panic!("{needle} not drawn:\n{}", rows.join("\n"));
    }

    #[test]
    fn the_list_puts_for_you_first_then_each_word() {
        let panel = TasksPanel::new();
        let shown = text(&draw(&panel, &view()));
        let expected = "\
┌Tasks───────────────────────────────────────────────────────────────┐
│ Tasks   Graph   1 need you · 1 ready                               │
│For you · 2                                                         │
│● T3        Needs you the count badge overflows its row at ten      │
│✓ T2        Ready     Reviewed                                      │
│                                                                    │
│Working · 1                                                         │
│◐ T1        Working   the rows draw; the counts next (62%)          │
│                                                                    │
│To do · 1                                                           │
│○ T5        To do     Sidebar badges                                │
│                                                                    │
│Done · 2                                                            │
│✔ T6        Done      Done                                          │
│✔ T4        Done      toasts: one per news item, deduped by s…      │
│                                                                    │
│last pass failed: T3 land: could not run git: No such file or       │
│directory (os error 2)                                              │
│j/k move · enter open · / filter · g graph/tasks · s x t o a d act  │
└────────────────────────────────────────────────────────────────────┘";
        let squash = |s: &str| {
            s.lines()
                .map(|l| l.trim_end_matches(['│', ' ']).trim_end().to_owned())
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(squash(&shown), squash(expected), "\n{shown}");
    }

    #[test]
    fn status_colours_are_the_desktops() {
        let panel = TasksPanel::new();
        let t = draw(&panel, &view());
        assert_eq!(
            fg_of(&t, "✔"),
            Color::Rgb(0x3d, 0xd6, 0x8c),
            "done is green"
        );
        assert_eq!(
            fg_of(&t, "◐"),
            Color::Rgb(0x5f, 0xd7, 0xff),
            "working is sky blue"
        );
        assert_eq!(
            fg_of(&t, "✓"),
            Color::Rgb(0x3d, 0xd6, 0x8c),
            "ready is green"
        );
        assert_eq!(fg_of(&t, "○"), Color::DarkGray, "to do is grey");
        // T3 failed an attempt (red); a plain needs-you row waits (yellow).
        assert_eq!(fg_of(&t, "●"), Color::Rgb(0xd7, 0x5f, 0x5f));
        assert_eq!(color(Tone::Waiting), Color::Rgb(0xf5, 0xb5, 0x44));
    }

    #[test]
    fn the_graph_hangs_a_task_under_its_dependency() {
        let mut panel = TasksPanel::new();
        let v = view();
        press(&mut panel, &v, KeyCode::Char('g'));
        assert_eq!(panel.mode(), Mode::Graph);
        let shown = text(&draw(&panel, &v));
        let lines: Vec<&str> = shown.lines().collect();
        let at = |needle: &str| lines.iter().position(|l| l.contains(needle)).expect(needle);
        assert!(shown.contains("TASKS · 2/6 done"), "{shown}");
        assert!(at("T6") == at("T1") + 1, "T6 sits under T1:\n{shown}");
        assert!(lines[at("T6")].contains("└─ ✔ T6"), "{shown}");
        assert!(lines[at("T1")].contains("working"), "{shown}");
        assert!(
            lines[at("T3")].contains("the count badge overflows"),
            "{shown}"
        );
    }

    #[test]
    fn a_queued_task_says_what_it_waits_on() {
        let mut v = view();
        for group in &mut v.groups {
            for row in &mut group.tasks {
                if row.id == "T5" {
                    row.deps = vec!["T1".to_owned()];
                }
            }
        }
        let rows = graph_rows(&v, "");
        let words = rows.iter().find_map(|r| match r {
            GraphRow::Task { row, words, .. } if row.id == "T5" => Some(words.clone()),
            _ => None,
        });
        assert_eq!(words.as_deref(), Some("waits T1"));
    }

    #[test]
    fn the_filter_narrows_both_views_and_escape_clears_it() {
        let mut panel = TasksPanel::new();
        let v = view();
        press(&mut panel, &v, KeyCode::Char('/'));
        typed(&mut panel, &v, "toast");
        let shown = text(&draw(&panel, &v));
        assert!(shown.contains("/toast_"), "{shown}");
        assert!(shown.contains("T4") && !shown.contains("T3"), "{shown}");
        press(&mut panel, &v, KeyCode::Enter);
        press(&mut panel, &v, KeyCode::Char('g'));
        let shown = text(&draw(&panel, &v));
        assert!(shown.contains("T4") && !shown.contains("T1"), "{shown}");
        press(&mut panel, &v, KeyCode::Char('/'));
        typed(&mut panel, &v, "zzz");
        let shown = text(&draw(&panel, &v));
        assert!(shown.contains("nothing matches “toastzzz”"), "{shown}");
        press(&mut panel, &v, KeyCode::Esc);
        assert_eq!(panel.filter(), "");
        assert!(!panel.editing);
    }

    #[test]
    fn typing_in_the_filter_does_not_fire_actions() {
        let mut panel = TasksPanel::new();
        let v = view();
        press(&mut panel, &v, KeyCode::Char('/'));
        let keyed = press(&mut panel, &v, KeyCode::Char('s'));
        assert!(keyed.handled && keyed.action.is_none());
        assert_eq!(panel.filter(), "s");
    }

    #[test]
    fn enter_opens_a_task_and_escape_goes_back() {
        let mut panel = TasksPanel::new();
        let v = view();
        press(&mut panel, &v, KeyCode::Char('j'));
        press(&mut panel, &v, KeyCode::Enter);
        let shown = text(&draw(&panel, &v));
        assert!(shown.contains("T2 Tab strip"), "{shown}");
        assert!(
            shown.contains("scope") && shown.contains("crates/shprd-tui"),
            "{shown}"
        );
        assert!(shown.contains("esc back"), "{shown}");
        assert!(press(&mut panel, &v, KeyCode::Esc).handled);
        assert!(text(&draw(&panel, &v)).contains("For you"));
        // With nothing open and no filter, escape is the app's (it quits).
        assert!(!press(&mut panel, &v, KeyCode::Esc).handled);
    }

    #[test]
    fn keys_post_the_existing_action_kinds_for_the_row_under_the_cursor() {
        let mut panel = quick();
        let v = view();
        let kind = |keyed: Keyed| {
            let (what, action) = keyed.action.expect("an action");
            (what, serde_json::to_value(action).unwrap()["kind"].clone())
        };
        press(&mut panel, &v, KeyCode::Char('j'));
        press(&mut panel, &v, KeyCode::Char('a'));
        let (what, k) = kind(press(&mut panel, &v, KeyCode::Char('a')));
        assert_eq!(
            (what.as_str(), k.as_str()),
            ("accept T2", Some("task.accept"))
        );
        assert_eq!(
            {
                press(&mut panel, &v, KeyCode::Char('s'));
                kind(press(&mut panel, &v, KeyCode::Char('s'))).1
            },
            "task.start"
        );
        assert_eq!(
            {
                press(&mut panel, &v, KeyCode::Char('x'));
                kind(press(&mut panel, &v, KeyCode::Char('x'))).1
            },
            "task.stop"
        );
        assert_eq!(
            {
                press(&mut panel, &v, KeyCode::Char('t'));
                kind(press(&mut panel, &v, KeyCode::Char('t'))).1
            },
            "task.retry"
        );
        assert_eq!(
            {
                press(&mut panel, &v, KeyCode::Char('o'));
                kind(press(&mut panel, &v, KeyCode::Char('o'))).1
            },
            "task.reopen"
        );
        assert!(press(&mut panel, &v, KeyCode::Char('z')).action.is_none());
    }

    #[test]
    fn a_drop_asks_twice() {
        let mut panel = quick();
        let v = view();
        let first = press(&mut panel, &v, KeyCode::Char('d'));
        assert!(first.action.is_none());
        assert_eq!(first.note.as_deref(), Some("press d again to drop T3"));
        // Another key calls it off.
        press(&mut panel, &v, KeyCode::Char('j'));
        assert!(press(&mut panel, &v, KeyCode::Char('d')).action.is_none());
        let sure = press(&mut panel, &v, KeyCode::Char('d'));
        let (what, action) = sure.action.expect("the drop");
        assert_eq!(what, "drop T2");
        assert_eq!(serde_json::to_value(action).unwrap()["kind"], "task.drop");
    }

    #[test]
    fn the_cursor_stops_at_either_end() {
        let mut panel = TasksPanel::new();
        let v = view();
        for _ in 0..20 {
            press(&mut panel, &v, KeyCode::Down);
        }
        assert_eq!(panel.cursor(&v).as_deref(), Some("T4"));
        for _ in 0..20 {
            press(&mut panel, &v, KeyCode::Up);
        }
        assert_eq!(panel.cursor(&v).as_deref(), Some("T3"));
    }

    #[test]
    fn a_board_with_nothing_says_so() {
        let panel = TasksPanel::new();
        let shown = text(&draw(&panel, &View::default()));
        assert!(shown.contains("no board yet"), "{shown}");
    }
}
