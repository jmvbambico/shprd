//! The chat panel: one space's conversation, a line to type into it, and the
//! question cards a person answers inline.
//!
//! The state and every decision (how a page folds in, what a typed line means,
//! what the screen shows) are pure, so a snapshot test draws a conversation from
//! a fixture. The blocking requests run on [`ChatWorker`]'s own thread, never on
//! the drawing thread. Pure chat: no strips, no board; the Tasks panel owns
//! those.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use shprd_api::dto::{
    AnswerAsk, AskDto, ChatAnswerDto, ChatAnswerItemDto, ChatDto, ChatMessageDto, ChatQuestionDto,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::client::Client;
use crate::view::{View, cut};

/// The coordinator's space name.
pub const COORDINATOR: &str = "coordinator";

/// How often the open chat asks for what it gained, ms.
pub const POLL_MS: u64 = 2_000;

/// How many of the newest messages are wrapped and drawn.
const HISTORY_CAP: usize = 300;

/// What a failed read is called, so only it frees the one read in flight.
const READING: &str = "reading the chat";

/// How many lines a page key scrolls.
const PAGE: usize = 8;

/// Which end of the conversation a page came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageKind {
    /// The newest messages (a read with no cursor).
    Newest,
    /// What was added after the cursor.
    Forward,
    /// The messages before the `older` cursor.
    Older,
}

/// One request for the worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `GET /api/chat`.
    Fetch {
        /// The space asked about.
        space: String,
        /// The forward cursor, or empty.
        since: String,
        /// The backward cursor, or empty.
        before: String,
        /// Which end the page is for.
        kind: PageKind,
        /// The conversation the read was made for; a page of an older one is dropped.
        generation: u64,
    },
    /// `POST /api/chat`.
    Send {
        /// The space typed into.
        space: String,
        /// The line.
        text: String,
    },
    /// `POST /api/chat/stop`.
    Stop {
        /// The space whose agent gets Escape.
        space: String,
    },
    /// `POST /api/chat/answer`.
    Answer(ChatAnswerDto),
    /// `POST /api/asks/answer`.
    AnswerAsk(AnswerAsk),
}

/// What the worker saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEvent {
    /// A page arrived.
    Page {
        /// Which end it is for.
        kind: PageKind,
        /// The page.
        page: Box<ChatDto>,
        /// The `generation` of the read it answers.
        generation: u64,
    },
    /// A write went through; the line is the word to show.
    Done {
        /// What happened, in a few words.
        what: String,
        /// A notice the service attached, when it did.
        notice: Option<String>,
    },
    /// A request failed.
    Failed {
        /// What was being done.
        what: String,
        /// Why.
        reason: String,
    },
}

/// The chat panel's state.
#[derive(Debug)]
pub struct ChatState {
    /// The space shown: `coordinator`, or a task's id.
    pub space: String,
    /// What has been read, oldest first.
    pub messages: Vec<ChatMessageDto>,
    /// The program whose record was read.
    pub program: Option<String>,
    session: Option<String>,
    cursor: String,
    /// Where earlier history starts, when there is more.
    pub older: Option<String>,
    /// Why the conversation is empty, when it is.
    pub note: Option<String>,
    /// The question the terminal waits on.
    pub question: Option<ChatQuestionDto>,
    /// What the service said it did first, shown once.
    pub notice: Option<String>,
    /// The last failure, in words.
    pub error: Option<String>,
    /// The line being typed.
    pub input: String,
    /// Lines scrolled up from the bottom.
    pub scroll: usize,
    loaded: bool,
    in_flight: bool,
    /// Counts space switches, so a page that was in flight across one is dropped.
    generation: u64,
    more: bool,
    want_older: bool,
    last_poll_ms: u64,
    max_scroll: Cell<usize>,
    /// The line last handed to the worker, put back when the send failed.
    last_sent: Option<String>,
    /// The ask a `!` line was started against, fixed when the `!` was typed.
    bang_ask: Option<String>,
    wrapped: RefCell<Option<(WrapKey, Vec<Line<'static>>)>>,
    /// How many of the newest messages are wrapped: [`HISTORY_CAP`], grown by
    /// every older page the person scrolls up to, so a page that was fetched
    /// is a page that shows.
    window: usize,
    /// Bumped by every page applied, so the wrap cache cannot keep lines that
    /// were built from other content of the same length.
    revision: u64,
}

/// What the wrapped conversation was built from; equal keys mean equal lines.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WrapKey {
    width: usize,
    count: usize,
    last_len: usize,
    notice: Option<String>,
    note: Option<String>,
    loaded: bool,
    window: usize,
    revision: u64,
}

impl Default for ChatState {
    fn default() -> Self {
        Self {
            space: COORDINATOR.to_owned(),
            messages: Vec::new(),
            program: None,
            session: None,
            cursor: String::new(),
            older: None,
            note: None,
            question: None,
            notice: None,
            error: None,
            input: String::new(),
            scroll: 0,
            loaded: false,
            in_flight: false,
            generation: 0,
            more: false,
            want_older: false,
            last_poll_ms: 0,
            max_scroll: Cell::new(0),
            last_sent: None,
            bang_ask: None,
            wrapped: RefCell::new(None),
            window: HISTORY_CAP,
            revision: 0,
        }
    }
}

impl ChatState {
    /// Moves to another space and forgets the old conversation.
    pub fn switch(&mut self, space: &str) {
        *self = Self {
            space: space.to_owned(),
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    /// The spaces a person can open: the coordinator, then each live task.
    pub fn spaces(view: &View) -> Vec<String> {
        let mut spaces = vec![COORDINATOR.to_owned()];
        for group in &view.groups {
            spaces.extend(group.tasks.iter().map(|task| task.id.clone()));
        }
        spaces
    }

    /// Opens the next (or previous) space, wrapping.
    pub fn step_space(&mut self, view: &View, forward: bool) {
        let spaces = Self::spaces(view);
        let at = spaces.iter().position(|s| *s == self.space).unwrap_or(0);
        let next = if forward {
            (at + 1) % spaces.len()
        } else {
            (at + spaces.len() - 1) % spaces.len()
        };
        let space = spaces[next].clone();
        self.switch(&space);
    }

    /// The next read to make, if one is due at `now_ms`.
    pub fn due(&mut self, now_ms: u64) -> Option<Command> {
        if self.in_flight {
            return None;
        }
        let command = if self.want_older {
            self.want_older = false;
            let before = self.older.clone()?;
            Command::Fetch {
                space: self.space.clone(),
                since: String::new(),
                before,
                kind: PageKind::Older,
                generation: self.generation,
            }
        } else if !self.loaded {
            Command::Fetch {
                space: self.space.clone(),
                since: String::new(),
                before: String::new(),
                kind: PageKind::Newest,
                generation: self.generation,
            }
        } else if self.more || now_ms.saturating_sub(self.last_poll_ms) >= POLL_MS {
            Command::Fetch {
                space: self.space.clone(),
                since: self.cursor.clone(),
                before: String::new(),
                kind: PageKind::Forward,
                generation: self.generation,
            }
        } else {
            return None;
        };
        self.in_flight = true;
        self.last_poll_ms = now_ms;
        Some(command)
    }

    /// Notes that a write was handed to the worker, so the answer to it is read
    /// at once.
    pub fn sent(&mut self) {
        self.last_poll_ms = 0;
    }

    /// Folds one worker event in.
    pub fn apply(&mut self, event: ChatEvent) {
        match event {
            ChatEvent::Page {
                kind,
                page,
                generation,
            } => {
                // A late page for a conversation left behind (another space, or
                // this one opened again) says nothing about the fetch now in
                // flight.
                if generation != self.generation || page.space != self.space {
                    return;
                }
                self.in_flight = false;
                self.revision = self.revision.wrapping_add(1);
                self.error = page.failure.clone();
                self.program = page.program.clone().or(self.program.take());
                self.note = page.note.clone();
                self.question = page.question.clone();
                match kind {
                    PageKind::Older => {
                        let mut merged = page.messages;
                        self.window = self.window.saturating_add(merged.len());
                        merged.append(&mut self.messages);
                        self.messages = merged;
                        self.older = page.older;
                    }
                    PageKind::Newest => {
                        self.window = HISTORY_CAP;
                        self.messages = page.messages;
                        self.older = page.older;
                        self.cursor = page.cursor;
                        self.session = page.session;
                        self.more = false;
                        self.loaded = true;
                    }
                    PageKind::Forward => {
                        if self.session.is_some() && page.session != self.session {
                            self.messages = page.messages;
                            self.older = page.older;
                            self.scroll = 0;
                        } else {
                            self.messages.extend(page.messages);
                        }
                        self.session = page.session.or(self.session.take());
                        self.cursor = page.cursor;
                        self.more = page.more;
                    }
                }
            }
            ChatEvent::Done { notice, .. } => {
                self.error = None;
                if notice.is_some() {
                    self.notice = notice;
                }
            }
            ChatEvent::Failed { what, reason } => {
                if what == READING {
                    self.in_flight = false;
                } else if what == "sending"
                    && self.input.is_empty()
                    && let Some(text) = self.last_sent.take()
                {
                    // The send did not go: the text comes back, not lost.
                    self.input = text;
                }
                self.error = Some(format!("{what}: {reason}"));
            }
        }
    }

    /// What a typed line means: a line starting with `!` answers the waiting
    /// card (the terminal's question first, else this space's open ask); any
    /// other line is sent to the agent. `Err` is the sentence to show.
    pub fn command_for(&self, view: &View, line: &str) -> Result<Command, String> {
        let line = line.trim();
        if line.is_empty() {
            return Err("nothing to send".to_owned());
        }
        let Some(arg) = line.strip_prefix('!').map(str::trim) else {
            return Ok(Command::Send {
                space: self.space.clone(),
                text: line.to_owned(),
            });
        };
        if arg.is_empty() {
            return Err("say what to answer after the !".to_owned());
        }
        let number = arg.parse::<usize>().ok();
        if let Some(dialog) = &self.question {
            // One part per question, split at `;`: choices by number (`1,3` for a
            // pick-several question), anything else as the typed answer.
            let parts: Vec<&str> = arg.split(';').map(str::trim).collect();
            if parts.len() != dialog.questions.len() {
                return Err(format!(
                    "this dialog has {} questions: answer each, split by ; (like !1; 2,3; words)",
                    dialog.questions.len()
                ));
            }
            let answers = parts
                .iter()
                .zip(&dialog.questions)
                .map(|(part, question)| {
                    let picks: Option<Vec<u32>> = part
                        .split(',')
                        .map(|n| {
                            n.trim()
                                .parse::<u32>()
                                .ok()
                                .filter(|n| (1..=question.options.len() as u32).contains(n))
                        })
                        .collect();
                    match picks {
                        Some(options) if !part.is_empty() => ChatAnswerItemDto {
                            options,
                            text: None,
                        },
                        _ => ChatAnswerItemDto {
                            options: Vec::new(),
                            text: Some((*part).to_owned()),
                        },
                    }
                })
                .collect();
            return Ok(Command::Answer(ChatAnswerDto {
                space: self.space.clone(),
                id: dialog.id.clone(),
                answers,
            }));
        }
        let asks = self.asks(view);
        let bound = match &self.bang_ask {
            Some(id) => match asks.iter().find(|ask| &ask.id == id) {
                Some(ask) => Some(*ask),
                None => return Err("the ask you were answering is gone; retype".to_owned()),
            },
            None => asks.first().copied(),
        };
        if let Some(ask) = bound {
            let answer = match number {
                Some(n) if (1..=ask.options.len()).contains(&n) => ask.options[n - 1].clone(),
                _ => arg.to_owned(),
            };
            return Ok(Command::AnswerAsk(AnswerAsk {
                task: ask.task.clone(),
                ask: ask.id.clone(),
                answer,
            }));
        }
        Err("nothing is waiting for an answer here".to_owned())
    }

    /// The open asks that belong to this space.
    pub fn asks<'a>(&self, view: &'a View) -> Vec<&'a AskDto> {
        let now_ms = crate::view::wall_clock_ms();
        view.asks
            .iter()
            .filter(|ask| ask.task == self.space && crate::view::ask_is_open(ask, now_ms))
            .collect()
    }

    /// Handles one key; a line the person sent is returned as a command.
    pub fn key(&mut self, key: KeyEvent, view: &View) -> Option<Command> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('x') if ctrl => {
                return Some(Command::Stop {
                    space: self.space.clone(),
                });
            }
            KeyCode::Char('n') if ctrl => self.step_space(view, true),
            KeyCode::Char('p') if ctrl => self.step_space(view, false),
            KeyCode::Char(c) if !ctrl => {
                if self.input.is_empty() && c == '!' {
                    self.bang_ask = self.asks(view).first().map(|ask| ask.id.clone());
                }
                self.input.push(c);
            }
            KeyCode::Backspace => {
                self.input.pop();
                if self.input.is_empty() {
                    self.bang_ask = None;
                }
            }
            KeyCode::Esc => {
                self.input.clear();
                self.bang_ask = None;
            }
            KeyCode::PageUp | KeyCode::Up => self.scroll_up(),
            KeyCode::PageDown | KeyCode::Down => {
                self.scroll = self.scroll.saturating_sub(PAGE);
            }
            KeyCode::Enter => match self.command_for(view, &self.input) {
                Ok(command) => {
                    self.last_sent = matches!(command, Command::Send { .. })
                        .then(|| std::mem::take(&mut self.input));
                    self.input.clear();
                    self.bang_ask = None;
                    self.error = None;
                    self.scroll = 0;
                    self.sent();
                    return Some(command);
                }
                Err(reason) => self.error = Some(reason),
            },
            _ => {}
        }
        None
    }

    /// Takes pasted text into the line: breaks become spaces, so a paste is
    /// one line the person reads and sends, never a line per Enter, and a `!`
    /// in the middle of it answers nothing.
    pub fn paste(&mut self, text: &str, view: &View) {
        let flat: String = text
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .collect();
        if self.input.is_empty() && flat.starts_with('!') {
            self.bang_ask = self.asks(view).first().map(|ask| ask.id.clone());
        }
        self.input.push_str(&flat);
    }

    fn scroll_up(&mut self) {
        let top = self.max_scroll.get();
        if self.scroll >= top && self.older.is_some() {
            self.want_older = true;
        }
        self.scroll = (self.scroll + PAGE).min(top.max(self.scroll));
    }

    /// The conversation as wrapped lines for `width` columns.
    pub fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let width = width.max(12);
        let key = WrapKey {
            width,
            count: self.messages.len(),
            last_len: self.messages.last().map_or(0, |m| m.text.len()),
            notice: self.notice.clone(),
            note: self.note.clone(),
            loaded: self.loaded,
            window: self.window,
            revision: self.revision,
        };
        if let Some((cached, lines)) = &*self.wrapped.borrow()
            && *cached == key
        {
            return lines.clone();
        }
        let lines = self.build_lines(width);
        *self.wrapped.borrow_mut() = Some((key, lines.clone()));
        lines
    }

    fn build_lines(&self, width: usize) -> Vec<Line<'static>> {
        let mut out = Vec::new();
        if let Some(note) = &self.notice {
            out.push(Line::from(Span::styled(
                note.clone(),
                Style::default().fg(Color::Yellow),
            )));
        }
        if self.messages.is_empty() {
            let text = match (&self.note, self.loaded) {
                (Some(note), _) => note.clone(),
                (None, true) => "no messages yet: say something below".to_owned(),
                (None, false) => "reading the conversation…".to_owned(),
            };
            out.push(Line::from(Span::styled(
                text,
                Style::default().fg(Color::DarkGray),
            )));
        }
        // Only the newest messages are wrapped: a long history costs no more.
        let from = self.messages.len().saturating_sub(self.window);
        for message in &self.messages[from..] {
            let (label, color) = if message.role == "user" {
                ("you   ", Color::LightCyan)
            } else {
                ("agent ", Color::LightGreen)
            };
            let body = wrap(&message.text, width.saturating_sub(label.len()));
            for (at, text) in body.into_iter().enumerate() {
                let head = if at == 0 { label } else { "      " };
                out.push(Line::from(vec![
                    Span::styled(
                        head.to_owned(),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(text),
                ]));
            }
            for tool in &message.tools {
                out.push(Line::from(Span::styled(
                    format!(
                        "      ⚙ {}",
                        cut(
                            &format!("{}: {}", tool.name, tool.summary),
                            width.saturating_sub(8)
                        )
                    ),
                    Style::default().fg(Color::DarkGray),
                )));
            }
            out.push(Line::default());
        }
        out
    }

    /// The cards that wait for an answer, as lines.
    pub fn cards(&self, view: &View, width: usize) -> Vec<Line<'static>> {
        let mut out = Vec::new();
        let warn = Style::default().fg(Color::LightRed);
        let dim = Style::default().fg(Color::DarkGray);
        if let Some(dialog) = &self.question {
            for (index, q) in dialog.questions.iter().enumerate() {
                let mut title = if q.header.is_empty() {
                    "question".to_owned()
                } else {
                    format!("question · {}", q.header)
                };
                if dialog.questions.len() > 1 {
                    title = format!("{title} ({} of {})", index + 1, dialog.questions.len());
                }
                if q.multi_select {
                    title.push_str(" · pick several");
                }
                out.push(Line::from(Span::styled(title, warn)));
                for text in wrap(&q.question, width) {
                    out.push(Line::from(text));
                }
                for (at, option) in q.options.iter().enumerate() {
                    let tail = if option.description.is_empty() {
                        String::new()
                    } else {
                        format!(" — {}", option.description)
                    };
                    out.push(Line::from(format!(
                        "  {}. {}{}",
                        at + 1,
                        option.label,
                        tail
                    )));
                    for text in option.preview.lines() {
                        out.push(Line::from(Span::styled(format!("       {text}"), dim)));
                    }
                }
            }
            out.push(Line::from(Span::styled(
                if dialog.questions.len() > 1 {
                    "answer with !<choice>; <choice>; … (1,3 picks several; words type your own)"
                        .to_owned()
                } else {
                    "answer with !<number> or !<words>".to_owned()
                },
                dim,
            )));
        }
        for ask in self.asks(view) {
            out.push(Line::from(Span::styled(
                format!("{} · {}", ask.task, ask_kind(ask)),
                warn,
            )));
            for text in wrap(&ask.text, width) {
                out.push(Line::from(text));
            }
            for (at, option) in ask.options.iter().enumerate() {
                out.push(Line::from(format!("  {}. {option}", at + 1)));
            }
            out.push(Line::from(Span::styled(
                "answer with !<number> or !<words>",
                dim,
            )));
        }
        out
    }

    /// Draws the panel.
    pub fn render(&self, frame: &mut Frame, area: Rect, view: &View) {
        let block = Block::default().borders(Borders::ALL).title("Chat");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let cards = self.cards(view, usize::from(inner.width));
        let card_h = u16::try_from(cards.len())
            .unwrap_or(u16::MAX)
            .min(inner.height / 2);
        let [head, body, card_area, input] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(card_h),
            Constraint::Length(if self.error.is_some() { 2 } else { 1 }),
        ])
        .areas(inner);
        let program = self.program.as_deref().unwrap_or("no program");
        let more = if self.older.is_some() {
            " · ↑ earlier"
        } else {
            ""
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    self.space.clone(),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" · {program}{more} · ^N/^P space · PgUp/PgDn scroll · ^X stop"),
                    Style::default().fg(Color::DarkGray),
                ),
            ])),
            head,
        );
        let lines = self.lines(usize::from(body.width));
        let height = usize::from(body.height);
        let max = lines.len().saturating_sub(height);
        self.max_scroll.set(max);
        let end = lines.len() - self.scroll.min(max);
        let start = end.saturating_sub(height);
        frame.render_widget(Paragraph::new(lines[start..end].to_vec()), body);
        frame.render_widget(Paragraph::new(cards), card_area);
        let mut prompt = vec![Line::from(vec![
            Span::styled("> ", Style::default().fg(Color::LightCyan)),
            Span::raw(self.input.clone()),
            Span::styled("▏", Style::default().fg(Color::DarkGray)),
        ])];
        if let Some(error) = &self.error {
            prompt.push(Line::from(Span::styled(
                error.clone(),
                Style::default().fg(Color::Red),
            )));
        }
        frame.render_widget(Paragraph::new(prompt), input);
    }
}

fn ask_kind(ask: &AskDto) -> &'static str {
    match ask.kind {
        shprd_api::dto::AskKindDto::Question => "question",
        shprd_api::dto::AskKindDto::Permission => "permission",
        shprd_api::dto::AskKindDto::Plan => "plan",
        shprd_api::dto::AskKindDto::Unknown => "request",
    }
}

/// Word-wraps `text` to `width` columns, keeping its own line breaks.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(4);
    let cols = |text: &str| UnicodeWidthStr::width(text);
    let mut out = Vec::new();
    for raw in text.lines() {
        let mut line = String::new();
        for word in raw.split_whitespace() {
            let mut word = word.to_owned();
            while cols(&word) > width {
                if !line.is_empty() {
                    out.push(std::mem::take(&mut line));
                }
                let mut head = String::new();
                let mut used = 0;
                let mut rest = word.chars().peekable();
                while let Some(&c) = rest.peek() {
                    let w = UnicodeWidthChar::width(c).unwrap_or(0);
                    if used + w > width && !head.is_empty() {
                        break;
                    }
                    used += w;
                    head.push(c);
                    rest.next();
                }
                word = rest.collect();
                out.push(head);
            }
            let used = cols(&line);
            if used > 0 && used + 1 + cols(&word) > width {
                out.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(&word);
        }
        out.push(line);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// The chat requests' thread: commands in, events out, one at a time.
pub struct ChatWorker {
    tx: Option<Sender<Command>>,
    events: Receiver<ChatEvent>,
    _worker: Option<JoinHandle<()>>,
}

impl ChatWorker {
    /// Starts the thread; a thread that cannot start is an error the caller
    /// shows, and every later `submit` says so.
    pub fn spawn(dir: PathBuf, repo: Option<String>) -> std::io::Result<Self> {
        let (tx, rx) = channel::<Command>();
        let (etx, events) = channel();
        let worker = thread::Builder::new()
            .name("shprd-tui-chat".to_owned())
            .spawn(move || {
                let mut client: Option<Client> = None;
                while let Ok(command) = rx.recv() {
                    if client.is_none() {
                        match Client::connect(&dir, repo.clone()) {
                            Ok(c) => client = Some(c),
                            Err(err) => {
                                let _ = etx.send(failed(&command, err.to_string()));
                                continue;
                            }
                        }
                    }
                    let Some(c) = client.as_ref() else { continue };
                    let event = run(c, &command);
                    if matches!(event, ChatEvent::Failed { .. }) {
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
            .ok_or_else(|| "chat is unavailable".to_owned())?
            .send(command)
            .map_err(|_| "chat is unavailable".to_owned())
    }

    /// The next event, if one is waiting.
    pub fn try_recv(&self) -> Option<ChatEvent> {
        self.events.try_recv().ok()
    }
}

fn failed(command: &Command, reason: String) -> ChatEvent {
    ChatEvent::Failed {
        what: match command {
            Command::Fetch { .. } => READING,
            Command::Send { .. } => "sending",
            Command::Stop { .. } => "stopping",
            Command::Answer(_) | Command::AnswerAsk(_) => "answering",
        }
        .to_owned(),
        reason,
    }
}

/// Runs one command against the service.
pub fn run(client: &Client, command: &Command) -> ChatEvent {
    let done = |what: &str, notice: Option<String>| ChatEvent::Done {
        what: what.to_owned(),
        notice,
    };
    let result = match command {
        Command::Fetch {
            space,
            since,
            before,
            kind,
            generation,
        } => client
            .chat_page(space, since, before)
            .map(|page| ChatEvent::Page {
                kind: *kind,
                page: Box::new(page),
                generation: *generation,
            }),
        Command::Send { space, text } => client
            .chat_send(space, text)
            .map(|reply| done("sent", reply.notice)),
        Command::Stop { space } => client.chat_stop(space).map(|_| done("stopped", None)),
        Command::Answer(body) => client.chat_answer(body).map(|_| done("answered", None)),
        Command::AnswerAsk(body) => client.answer_ask(body).map(|_| done("answered", None)),
    };
    result.unwrap_or_else(|err| failed(command, err.to_string()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use shprd_api::dto::{AskKindDto, ChatOptionDto, ChatQuestionItemDto, ChatToolDto};

    fn msg(role: &str, text: &str) -> ChatMessageDto {
        ChatMessageDto {
            role: role.to_owned(),
            text: text.to_owned(),
            tools: vec![],
            at_ms: None,
            attachments: vec![],
        }
    }

    fn page(space: &str, messages: Vec<ChatMessageDto>, cursor: &str) -> ChatDto {
        ChatDto {
            space: space.to_owned(),
            program: Some("claude".to_owned()),
            session: Some("s1".to_owned()),
            messages,
            cursor: cursor.to_owned(),
            more: false,
            older: None,
            note: None,
            question: None,
            failure: None,
        }
    }

    fn question() -> ChatQuestionDto {
        ChatQuestionDto {
            id: "q1".to_owned(),
            questions: vec![ChatQuestionItemDto {
                header: "Scope".to_owned(),
                question: "Which crate should I touch?".to_owned(),
                options: vec![
                    ChatOptionDto {
                        label: "shprd-tui".to_owned(),
                        description: "the terminal client".to_owned(),
                        preview: String::new(),
                    },
                    ChatOptionDto {
                        label: "shprd-server".to_owned(),
                        description: String::new(),
                        preview: String::new(),
                    },
                ],
                multi_select: false,
            }],
        }
    }

    fn ask() -> AskDto {
        AskDto {
            id: "a1".to_owned(),
            task: "T1".to_owned(),
            kind: AskKindDto::Permission,
            text: "May I run cargo test?".to_owned(),
            options: vec!["allow".to_owned(), "deny".to_owned()],
            created_at_ms: 0,
            expires_at_ms: None,
        }
    }

    fn dump(state: &ChatState, view: &View, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| state.render(f, f.area(), view)).unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(usize::from(w))
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn loaded(messages: Vec<ChatMessageDto>) -> ChatState {
        let mut state = ChatState::default();
        let command = state.due(0).unwrap();
        assert!(matches!(
            command,
            Command::Fetch {
                kind: PageKind::Newest,
                ..
            }
        ));
        state.apply(ChatEvent::Page {
            kind: PageKind::Newest,
            page: Box::new(page(COORDINATOR, messages, "c1")),
            generation: 0,
        });
        state
    }

    #[test]
    fn the_conversation_draws_by_its_words() {
        let mut first = msg("assistant", "I will read the crate first.");
        first.tools.push(ChatToolDto {
            name: "Bash".to_owned(),
            summary: "ls crates".to_owned(),
        });
        let mut state = loaded(vec![msg("user", "build the chat panel"), first]);
        state.input = "hello".to_owned();
        let text = dump(&state, &View::default(), 70, 14);
        for part in [
            "coordinator",
            "claude",
            "you   build the chat panel",
            "agent I will read the crate first.",
            "⚙ Bash: ls crates",
            "> hello",
        ] {
            assert!(text.contains(part), "{part} missing from:\n{text}");
        }
    }

    #[test]
    fn an_empty_conversation_says_why() {
        let mut state = ChatState::default();
        assert!(dump(&state, &View::default(), 60, 8).contains("reading the conversation"));
        let mut empty = page(COORDINATOR, vec![], "");
        empty.note = Some("the coordinator has not started".to_owned());
        state.apply(ChatEvent::Page {
            kind: PageKind::Newest,
            page: Box::new(empty),
            generation: 0,
        });
        assert!(dump(&state, &View::default(), 60, 8).contains("the coordinator has not started"));
    }

    #[test]
    fn forward_pages_append_and_a_new_session_replaces() {
        let mut state = loaded(vec![msg("user", "one")]);
        assert!(state.due(100).is_none(), "not due before the poll interval");
        let Some(Command::Fetch { since, kind, .. }) = state.due(POLL_MS) else {
            panic!("a forward read is due");
        };
        assert_eq!((since.as_str(), kind), ("c1", PageKind::Forward));
        assert!(state.due(POLL_MS + 1).is_none(), "one read at a time");
        state.apply(ChatEvent::Page {
            kind: PageKind::Forward,
            page: Box::new(page(COORDINATOR, vec![msg("assistant", "two")], "c2")),
            generation: 0,
        });
        assert_eq!(state.messages.len(), 2);
        state.due(2 * POLL_MS).unwrap();
        let mut fresh = page(COORDINATOR, vec![msg("user", "new session")], "n1");
        fresh.session = Some("s2".to_owned());
        state.apply(ChatEvent::Page {
            kind: PageKind::Forward,
            page: Box::new(fresh),
            generation: 0,
        });
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].text, "new session");
    }

    #[test]
    fn scrollback_pages_older_history_in_front() {
        let mut newest = page(COORDINATOR, vec![msg("user", "late")], "c9");
        newest.older = Some("o1".to_owned());
        let mut state = ChatState::default();
        state.due(0).unwrap();
        state.apply(ChatEvent::Page {
            kind: PageKind::Newest,
            page: Box::new(newest),
            generation: 0,
        });
        // Nothing to scroll yet; asking for more at the top wants the older page.
        let view = View::default();
        state.key(KeyEvent::from(KeyCode::PageUp), &view);
        let Some(Command::Fetch { before, kind, .. }) = state.due(1) else {
            panic!("an older read is due");
        };
        assert_eq!((before.as_str(), kind), ("o1", PageKind::Older));
        let mut early = page(COORDINATOR, vec![msg("user", "early")], "ignored");
        early.older = None;
        state.apply(ChatEvent::Page {
            kind: PageKind::Older,
            page: Box::new(early),
            generation: 0,
        });
        assert_eq!(state.messages[0].text, "early");
        assert_eq!(state.messages[1].text, "late");
        assert!(state.older.is_none());
        assert_eq!(state.cursor, "c9", "an older page leaves the cursor alone");
    }

    #[test]
    fn an_older_page_past_the_cap_is_wrapped_and_shown() {
        let many: Vec<_> = (0..HISTORY_CAP)
            .map(|n| msg("user", &format!("late {n}")))
            .collect();
        let mut newest = page(COORDINATOR, many, "c9");
        newest.older = Some("o1".to_owned());
        let mut state = ChatState::default();
        state.due(0).unwrap();
        state.apply(ChatEvent::Page {
            kind: PageKind::Newest,
            page: Box::new(newest),
            generation: 0,
        });
        let before = state.lines(60);
        assert!(!before.iter().any(|l| l.to_string().contains("earliest")));
        let early = page(COORDINATOR, vec![msg("user", "earliest")], "ignored");
        state.apply(ChatEvent::Page {
            kind: PageKind::Older,
            page: Box::new(early),
            generation: 0,
        });
        let after = state.lines(60);
        assert!(
            after.iter().any(|l| l.to_string().contains("earliest")),
            "a fetched older page must show"
        );
    }

    #[test]
    fn scrolling_up_shows_earlier_lines() {
        let many: Vec<_> = (0..30).map(|n| msg("user", &format!("line {n}"))).collect();
        let mut state = loaded(many);
        let view = View::default();
        let bottom = dump(&state, &view, 40, 10);
        assert!(
            bottom.contains("line 29") && !bottom.contains("line 0 "),
            "{bottom}"
        );
        state.key(KeyEvent::from(KeyCode::PageUp), &view);
        let up = dump(&state, &view, 40, 10);
        assert!(!up.contains("line 29"), "{up}");
    }

    #[test]
    fn a_typed_line_is_sent_and_a_bang_line_answers() {
        let mut state = loaded(vec![]);
        let mut view = View::default();
        assert_eq!(
            state.command_for(&view, "  hi there "),
            Ok(Command::Send {
                space: COORDINATOR.to_owned(),
                text: "hi there".to_owned()
            })
        );
        assert!(state.command_for(&view, "").is_err());
        assert!(state.command_for(&view, "!1").is_err(), "nothing waits");
        state.question = Some(question());
        let Ok(Command::Answer(by_number)) = state.command_for(&view, "!2") else {
            panic!("a choice");
        };
        assert_eq!(
            by_number.answers,
            vec![ChatAnswerItemDto {
                options: vec![2],
                text: None
            }]
        );
        assert_eq!(by_number.id, "q1");
        let Ok(Command::Answer(by_words)) = state.command_for(&view, "!the tui") else {
            panic!("words");
        };
        assert_eq!(by_words.answers[0].text.as_deref(), Some("the tui"));
        let Ok(Command::Answer(out_of_range)) = state.command_for(&view, "!7") else {
            panic!("words");
        };
        assert_eq!(out_of_range.answers[0].text.as_deref(), Some("7"));
        let mut several = question();
        several.questions.push(several.questions[0].clone());
        state.question = Some(several);
        assert!(
            state
                .command_for(&view, "!1")
                .unwrap_err()
                .contains("2 questions")
        );
        let Ok(Command::Answer(both)) = state.command_for(&view, "!1; 1,2") else {
            panic!("two answers");
        };
        assert_eq!(both.answers[1].options, vec![1, 2]);
        state.question = None;
        state.switch("T1");
        view.asks.push(ask());
        assert_eq!(
            state.command_for(&view, "!2"),
            Ok(Command::AnswerAsk(AnswerAsk {
                task: "T1".to_owned(),
                ask: "a1".to_owned(),
                answer: "deny".to_owned()
            }))
        );
        state.switch("T2");
        assert!(
            state.command_for(&view, "!1").is_err(),
            "another space's ask"
        );
    }

    #[test]
    fn an_expired_ask_is_not_offered() {
        let state = loaded(vec![]);
        let mut view = View::default();
        let mut expired = ask();
        expired.expires_at_ms = Some(1);
        view.asks.push(expired);
        let mut state = state;
        state.switch("T1");
        assert!(state.asks(&view).is_empty(), "an expired ask is hidden");
    }

    #[test]
    fn question_and_ask_cards_draw_inline() {
        let mut state = loaded(vec![msg("assistant", "Need a decision.")]);
        state.question = Some(question());
        let mut view = View::default();
        let text = dump(&state, &view, 70, 18);
        for part in [
            "question · Scope",
            "Which crate should I touch?",
            "1. shprd-tui — the terminal client",
            "2. shprd-server",
            "answer with !<number>",
        ] {
            assert!(text.contains(part), "{part} missing from:\n{text}");
        }
        state.question = None;
        state.switch("T1");
        view.asks.push(ask());
        let text = dump(&state, &view, 70, 18);
        assert!(text.contains("T1 · permission") && text.contains("May I run cargo test?"));
        assert!(
            text.contains("1. allow") && text.contains("2. deny"),
            "{text}"
        );
    }

    #[test]
    fn keys_type_send_stop_and_switch_spaces() {
        let mut state = loaded(vec![]);
        let view = View::default();
        for c in "hey".chars() {
            assert!(state.key(KeyEvent::from(KeyCode::Char(c)), &view).is_none());
        }
        state.key(KeyEvent::from(KeyCode::Backspace), &view);
        assert_eq!(state.input, "he");
        let sent = state.key(KeyEvent::from(KeyCode::Enter), &view);
        assert_eq!(
            sent,
            Some(Command::Send {
                space: COORDINATOR.to_owned(),
                text: "he".to_owned()
            })
        );
        assert!(state.input.is_empty());
        let stop = state.key(
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            &view,
        );
        assert_eq!(
            stop,
            Some(Command::Stop {
                space: COORDINATOR.to_owned()
            })
        );
        state.key(KeyEvent::from(KeyCode::Enter), &view);
        assert!(state.error.is_some(), "an empty line is refused in words");
    }

    #[test]
    fn spaces_are_the_coordinator_then_tasks_and_switching_resets() {
        let mut view = View::default();
        view.groups.push(crate::view::Group {
            status: shprd_api::dto::DerivedStatusDto::Working,
            word: "Working",
            tasks: vec![crate::view::TaskRow {
                id: "T1".to_owned(),
                title: "t".to_owned(),
                status: shprd_api::dto::DerivedStatusDto::Working,
                word: "Working",
                glyph: '▶',
                tone: crate::view::Tone::Blue,
                line: String::new(),
                for_you: false,
                progress: None,
                deps: vec![],
                phase: None,
                lifecycle: shprd_api::dto::TaskStatusDto::Working,
                scope: vec![],
                acceptance: vec![],
            }],
        });
        assert_eq!(ChatState::spaces(&view), vec!["coordinator", "T1"]);
        let mut state = loaded(vec![msg("user", "x")]);
        state.step_space(&view, true);
        assert_eq!(state.space, "T1");
        assert!(state.messages.is_empty(), "the old conversation is gone");
        state.step_space(&view, true);
        assert_eq!(state.space, COORDINATOR);
        // A late page for the space left behind is ignored.
        state.apply(ChatEvent::Page {
            kind: PageKind::Newest,
            page: Box::new(page("T1", vec![msg("user", "stale")], "z")),
            generation: 0,
        });
        assert!(state.messages.is_empty());
    }

    #[test]
    fn a_page_from_before_re_entering_the_space_is_dropped() {
        let mut state = ChatState::default();
        state.switch("T1");
        let Some(Command::Fetch {
            generation: old, ..
        }) = state.due(0)
        else {
            panic!("a fetch is due");
        };
        state.switch("T2");
        state.switch("T1");
        assert!(state.due(0).is_some(), "the new visit asks again");
        state.apply(ChatEvent::Page {
            kind: PageKind::Newest,
            page: Box::new(page("T1", vec![msg("user", "stale")], "z")),
            generation: old,
        });
        assert!(state.messages.is_empty(), "the stale page was not applied");
        assert!(
            state.due(0).is_none(),
            "the visit's own read is still in flight"
        );
    }

    #[test]
    fn a_failed_write_does_not_free_the_read_in_flight() {
        let mut state = loaded(vec![]);
        state.due(POLL_MS).unwrap();
        state.apply(ChatEvent::Failed {
            what: "sending".to_owned(),
            reason: "boom".to_owned(),
        });
        assert!(state.due(POLL_MS + 1).is_none());
        assert_eq!(state.error.as_deref(), Some("sending: boom"));
        state.apply(ChatEvent::Failed {
            what: READING.to_owned(),
            reason: "away".to_owned(),
        });
        assert!(
            state.due(2 * POLL_MS + 2).is_some(),
            "a failed read is retried"
        );
    }

    #[test]
    fn wrap_breaks_words_and_keeps_newlines() {
        assert_eq!(wrap("aaa bbb ccc", 7), vec!["aaa bbb", "ccc"]);
        assert_eq!(wrap("a\nb", 10), vec!["a", "b"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
    }
}
