//! Handing a brief to an agent CLI shprd has just started.
//!
//! `spawn` (a task's agent), `review` (a reviewer) and `watch` (a notice typed
//! into an orchestrator) all start a process and then have to get text into it
//! once the program will read it. The decisions that are not verb-specific live
//! here and are made once: the argv-flag rules, how long to wait, whether a
//! prompt of the CLI's own is in the way, and — the part that is not the same on
//! every host — which evidence counts as "the program is up" ([`Readiness`]).
//!
use std::time::{Duration, Instant};

use shprd_agents::spec::{BlockingPrompt, LaunchSpec};
use shprd_mux::{AgentState, Host, Key, PaneId};

/// The model-argument template to render, empty when no model is chosen.
///
/// A spec's `model_args` use the `{model}` placeholder, so rendering them for
/// an agent line that names no model fails on a placeholder nobody filled.
/// An orchestrator configured as plain `sh` is the normal case: it has no
/// `/model` segment and its CLI needs no model flag at all.
pub fn model_args<'a>(launch: &'a LaunchSpec, model: Option<&str>) -> &'a [String] {
    if model.is_some() {
        &launch.model_args
    } else {
        &[]
    }
}

/// How many lines of a pane the blocking-prompt check reads.
const BLOCKING_PROMPT_LINES: usize = 40;

/// How many lines of a pane the readiness check reads.
///
/// Every program draws its input box and its status footer at the bottom of the
/// screen, so the line that says "I can take a turn" is in the last few rows —
/// but how far up depends on the program and the pane's height, and a line of
/// scrollback above it may still belong to the start-up banner.
const READY_LINES: usize = 40;

/// How many times a prompt shprd may answer is answered before the pane is left
/// to the person: Enter on a dialog that comes back is not what fixes it.
const MAX_ANSWERS: u8 = 6;

/// How often the wait re-asks the host whether the agent is up yet.
const READY_POLL: Duration = Duration::from_millis(250);

/// How long a launched CLI gets to be detected as an agent before shprd gives
/// up on delivering its brief.
const DEFAULT_READY_WAIT: Duration = Duration::from_secs(60);

/// The environment variable that overrides [`DEFAULT_READY_WAIT`], in
/// milliseconds. Tests set it to `0` (deliver nothing, warn) or a small value.
const READY_WAIT_ENV: &str = "SHPRD_AGENT_READY_TIMEOUT_MS";

/// The one-line message an agent gets when its brief already arrived as an
/// argument (a system prompt).
///
/// Such a CLI starts idle, waiting for a first turn, so the brief alone would
/// leave it sitting there. One line, because it travels through the same
/// prompt path a typed brief does.
pub const KICKOFF: &str = "Start now: follow the brief in your system prompt.";

/// How handing a brief to a freshly launched agent ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// The agent took the brief as its first turn, and this is what said it was
    /// ready for it.
    Delivered {
        /// Where the readiness came from.
        ready: ReadyBy,
    },
    /// The brief never arrived; the string says why, for the caller's warning.
    NotDelivered(String),
    /// The CLI is showing a prompt of its own and waits for a human to answer
    /// it; the string names that prompt. Nothing was typed into the pane.
    Blocked {
        /// The [`BlockingPrompt::name`] the screen matched.
        prompt: String,
    },
}

/// What said a program was ready for its brief.
///
/// A launch records this beside the attempt, because the two are different
/// facts about the run: a host that reported the agent is a host shprd can
/// follow, and a program read off its own ready line is one whose status the
/// host cannot give (M10 gate, bug 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyBy {
    /// The host reported the program's own agent state.
    HostStatus,
    /// The host cannot report this program, so the line its harness names was
    /// read off the bottom of its pane.
    ReadyLine,
}

impl ReadyBy {
    /// The word the launch record carries.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HostStatus => "host-status",
            Self::ReadyLine => "ready-line",
        }
    }
}

impl Delivery {
    /// The reason the brief did not arrive, or `None` when it did.
    ///
    /// A blocked agent gets a sentence, not just the prompt's name: the human
    /// reads it as a warning, and it says what to do about it.
    pub fn reason(&self) -> Option<String> {
        match self {
            Self::Delivered { .. } => None,
            Self::NotDelivered(reason) => Some(reason.clone()),
            Self::Blocked { prompt } => Some(format!(
                "waiting on its \"{prompt}\" prompt: answer it in that tab, then resend the brief"
            )),
        }
    }

    /// Plain words for what stopped the brief when a known prompt did, naming
    /// the program: `claude is asking to trust the folder`. `None` when the
    /// brief arrived or was lost for no known reason.
    pub fn blocked_by(&self, program: &str) -> Option<String> {
        match self {
            Self::Blocked { prompt } if prompt == FIRST_RUN_PROMPT => {
                Some(FIRST_RUN_FIX.to_string())
            }
            Self::Blocked { prompt } if prompt == "folder trust" => {
                Some(format!("{program} is asking to trust the folder"))
            }
            Self::Blocked { prompt } => {
                Some(format!("{program} is waiting on its \"{prompt}\" prompt"))
            }
            Self::Delivered { .. } | Self::NotDelivered(_) => None,
        }
    }

    /// What the card's default action says when a known prompt stopped the
    /// brief: the cause, and what to do about it. `None` when none did.
    ///
    /// An unfinished first run is not answered in the agent's own tab (it is
    /// finished once, in a terminal), so its sentence says that instead.
    pub fn blocked_action(&self, program: &str) -> Option<String> {
        match self {
            Self::Blocked { prompt } if prompt == FIRST_RUN_PROMPT => {
                Some(format!("{FIRST_RUN_FIX}, then resend the brief"))
            }
            _ => self
                .blocked_by(program)
                .map(|cause| format!("{cause}: answer it in the tab, then resend the brief")),
        }
    }

    /// How the agent was ready, when the brief arrived.
    pub fn ready(&self) -> Option<ReadyBy> {
        match self {
            Self::Delivered { ready } => Some(*ready),
            Self::NotDelivered(_) | Self::Blocked { .. } => None,
        }
    }
}

/// The [`BlockingPrompt::name`] of a start-up screen that belongs to a program's
/// unfinished first run (Antigravity's color scheme picker, its sign-in welcome
/// and its folder-trust question), which nothing shprd types can finish.
pub const FIRST_RUN_PROMPT: &str = "first run";

/// What a person does about an unfinished Antigravity first run. Shown on the
/// needs-you card and in `shprd doctor`.
pub const FIRST_RUN_FIX: &str = "Finish Antigravity's first run: open a terminal, run agy once, pick a color scheme and sign in";

/// How long to wait for an agent to be detected, from the environment.
pub fn ready_wait() -> Duration {
    parse_wait(std::env::var(READY_WAIT_ENV).ok().as_deref())
}

/// [`ready_wait`] without the environment, so a test can prove the parse.
fn parse_wait(raw: Option<&str>) -> Duration {
    raw.and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or(DEFAULT_READY_WAIT, Duration::from_millis)
}

/// What a freshly launched program's pane says is ready for the brief.
///
/// The harness file's facts, as the delivery needs them: the lines the program
/// prints when its TUI can take a turn, the prompts it may be waiting on a
/// human to answer, and whether the host can report this program's status at
/// all.
#[derive(Debug, Clone, Copy, Default)]
pub struct Readiness<'a> {
    /// The lines the program's TUI prints once it accepts a turn
    /// ([`shprd_agents::harness::Harness::ready_lines`]).
    pub lines: &'a [String],
    /// The prompts the program raises and waits on a human to answer.
    pub prompts: &'a [BlockingPrompt],
    /// Whether this program has any status source that is not a plugin or hook
    /// the host carries, from its `[status] sources`
    /// ([`shprd_agents::spec::StatusSpec::needs_the_host`]).
    ///
    /// `false` is the OpenCode/Kilo case: every real source the harness names is
    /// one a plugin or hook provides, so a host without the report method has no
    /// way to hear from the program at all.
    pub own_status: bool,
}

/// Types `text` into `pane` as the agent's first turn, submitted, once the
/// program is ready for it.
///
/// Nothing a `Host` reports tells shprd that a terminal UI is *reading input*:
/// `agent_state` only says a process was recognised as an agent, and both herdr
/// and a herdr-core say that while the TUI is still painting. A brief typed then
/// is pasted into a program that has not started listening, and it is lost with
/// no error — which is exactly what the M10 gate saw with opencode.
///
/// So which evidence is asked for first depends on the program, and the first
/// that answers wins ([`await_ready`] carries the argument):
///
/// 1. **a program that reports itself** (`pi`'s OSC 7501): the host's status is
///    the program's own word, so it is asked for first
///    ([`ReadyBy::HostStatus`]);
/// 2. **a program only a plugin reports** (`opencode`, `kilo`, `codex`,
///    `claude`'s hooks): the host's status is the *host's* reading of a process
///    it merely recognised, so the program's own ready line is asked for first
///    ([`ReadyBy::ReadyLine`]) — the only evidence its TUI has finished starting;
/// 3. **a program that names no ready line**: the host's status, and nothing
///    else. A pane with text on it is not evidence — a CLI that crashed on
///    start-up leaves its error message there, and typing a brief into it would
///    be reported as delivered. A file that names no line is one shprd cannot
///    check on a host that cannot report, and the launch says so;
/// 4. a named ready line that never appeared is still answered by the host's
///    own word once the wait runs out on a painted pane: a prompt whose wording
///    changed in a newer build must not cost the run its agent.
///
/// Nothing here is fatal — a brief that never lands is reported to the human,
/// not turned into a failed launch, because the process itself is up either
/// way.
pub fn deliver_brief(
    mux: &dyn Host,
    pane: &PaneId,
    text: &str,
    readiness: &Readiness<'_>,
    wait: Duration,
) -> Delivery {
    let ready = match await_ready(mux, pane, readiness, wait) {
        Ok(Ready::Ready(ready)) => ready,
        Ok(Ready::Blocked(prompt)) => return Delivery::Blocked { prompt },
        Err(reason) => return Delivery::NotDelivered(reason),
    };
    match mux.write(pane, &shprd_watch::records::from_shprd(text), true) {
        Ok(()) => match confirm_taken(mux, pane, text) {
            Ok(()) => Delivery::Delivered { ready },
            Err(reason) => Delivery::NotDelivered(reason),
        },
        Err(err) => Delivery::NotDelivered(format!("the host refused the prompt: {err}")),
    }
}

/// How long the confirm step waits for the kickoff to leave the input box.
const CONFIRM_WAIT: Duration = Duration::from_millis(2000);

/// How many characters of the kickoff's first line the confirm step looks for.
const CONFIRM_SNIPPET: usize = 30;

/// Confirms the program took the kickoff (A44, NA3): after the write, the
/// kickoff's first words must not still sit in the input box at the bottom of
/// the pane. When they do, Enter is pressed once more, and a kickoff still
/// there after that is reported as not delivered instead of recorded as sent.
///
/// A kickoff the program folds into a placeholder (`[Pasted text +20 lines]`)
/// never shows its words, so it reads as taken: this catches the lost-Enter
/// case, not every one.
fn confirm_taken(mux: &dyn Host, pane: &PaneId, text: &str) -> Result<(), String> {
    let Some(snippet) = kickoff_snippet(text) else {
        return Ok(());
    };
    for attempt in 0..2 {
        let start = Instant::now();
        loop {
            if !in_input_box(mux, pane, &snippet) {
                return Ok(());
            }
            if start.elapsed() >= CONFIRM_WAIT {
                break;
            }
            std::thread::sleep(READY_POLL);
        }
        if attempt == 0 && mux.keys(pane, &[Key::Enter]).is_err() {
            break;
        }
    }
    Err(String::from(
        "the kickoff was typed but is still in the input box: the program did not take it",
    ))
}

/// The lowercased start of the kickoff's first non-empty line.
fn kickoff_snippet(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let snippet: String = line.chars().take(CONFIRM_SNIPPET).collect();
    Some(snippet.to_lowercase())
}

/// Whether one of the pane's last lines is an input line (`>`, `❯`, boxed or
/// not) that holds `snippet`.
fn in_input_box(mux: &dyn Host, pane: &PaneId, snippet: &str) -> bool {
    let Ok(screen) = mux.read(pane, 8) else {
        return false;
    };
    screen.to_lowercase().lines().rev().take(8).any(|line| {
        let line = line
            .trim_start()
            .trim_start_matches(['│', '┃', '|'])
            .trim_start();
        line.strip_prefix('\u{276f}')
            .or_else(|| line.strip_prefix('>'))
            .is_some_and(|rest| rest.contains(snippet))
    })
}

/// What the wait found: ready (and how), or a prompt waiting on a human.
enum Ready {
    /// The program can take its brief.
    Ready(ReadyBy),
    /// The program is waiting on its own prompt, named here.
    Blocked(String),
}

/// Polls until the program is ready for its brief, or `wait` runs out.
///
/// Which evidence is asked for first depends on whether the program reports
/// itself, because the two are not equally trustworthy:
///
/// - **a program that reports for itself** (`pi`'s OSC 7501) has a host status
///   that *is* the program's own word, so it is asked for first and is enough.
///   That keeps a program whose file names a line fast when the line happens to
///   be missing from a resumed session's footer;
/// - **a program that only a plugin reports** (`opencode`, `kilo`, `codex`,
///   `claude`'s hooks) has a host status that is the *host's* word, and both
///   herdr and a herdr-core call a program an idle agent the moment they see its
///   process — before its TUI reads input. So its own ready line is asked for
///   first, and the host's word is the last resort once the wait has run out on
///   a pane that has plainly painted something.
fn await_ready(
    mux: &dyn Host,
    pane: &PaneId,
    readiness: &Readiness<'_>,
    wait: Duration,
) -> Result<Ready, String> {
    // Whether the host can report *this program* at all. `own_status` is the
    // program's own reporter (OSC 7501); a program whose sources are all
    // plugins additionally needs the host to carry a report
    // (`Capabilities::agent_reports`), because that is the method its plugin
    // calls. A core without one is where the plugin silently no-ops, and
    // waiting for a status nobody sends is the bug this whole path exists for.
    let caps = mux.capabilities();
    let host_reports = caps.agent_state && (readiness.own_status || caps.agent_reports);
    // The program's own word is the status only when it reports itself; a
    // plugin's status is the host's reading of a program it merely recognises.
    let own_word = host_reports && readiness.own_status;
    let named = !readiness.lines.is_empty();
    let start = Instant::now();
    let mut answered = 0u8;
    loop {
        // The CLI may ask its own user something before it ever becomes an
        // agent, and wait there silently: report that instead of timing out.
        // This is checked first on every poll, because a blocking prompt is the
        // one screen shprd must never type over.
        if let Some(prompt) = showing_prompt(mux, pane, readiness.prompts) {
            // A prompt shprd may answer (the folder shprd itself made) is answered
            // a few times, then the pane is left to the person: a dialog that does
            // not go away is not one Enter fixes.
            if let Some(choice) = prompt.answer.as_deref()
                && answered < MAX_ANSWERS
                && let Some(key) = key_for_choice(mux, pane, choice)
                && mux.keys(pane, &[key]).is_ok()
            {
                answered += 1;
                std::thread::sleep(READY_POLL);
                continue;
            }
            return Ok(Ready::Blocked(prompt.name.clone()));
        }
        // A menu on the screen is a dialog, whatever else is visible: a ready
        // line left above it must not send the kickoff onto its highlight (A52).
        if let Ok(screen) = mux.read(pane, READY_LINES)
            && looks_like_menu(&screen)
        {
            return Ok(Ready::Blocked(String::from(UNKNOWN_MENU)));
        }
        if own_word {
            // The program's own status says a TUI is up, not that it reads
            // input: pi reports `idle` while it is still drawing, and a kickoff
            // typed then is lost (A44). So a program that names a ready line
            // needs the line as well as the status; one that names none has
            // only the status to go on.
            let line = screen_ready(mux, pane, readiness.lines);
            if host_is_up(mux, pane) && (!named || line.is_some()) {
                return Ok(Ready::Ready(ReadyBy::HostStatus));
            }
            // A program that reports itself and does not, on a host that can
            // hear it, is still given the chance its screen offers: a build that
            // stops reporting must not lose its brief.
            if let Some(ready) = line {
                return Ok(Ready::Ready(ready));
            }
        } else if named {
            // A plugin-only program: its own line is the only evidence that its
            // TUI has finished starting, so it is asked for on every poll.
            if let Some(ready) = screen_ready(mux, pane, readiness.lines) {
                return Ok(Ready::Ready(ready));
            }
        } else if host_reports && host_is_up(mux, pane) {
            return Ok(Ready::Ready(ReadyBy::HostStatus));
        }
        let waited = start.elapsed();
        if waited >= wait {
            // The wait ran out. A named line that never appeared is answered by
            // the host's own word when it has one and the pane has painted
            // something, so a program whose prompt wording changed still gets
            // its brief rather than costing the run its agent. Anything else is
            // a lost brief, reported with why.
            let screen = mux.read(pane, READY_LINES).unwrap_or_default();
            let painted = !screen.trim().is_empty();
            // A menu at the bottom of the pane is a dialog whose wording no
            // pattern knew (a reworded folder-trust prompt, a start-up question
            // of a program that names none): typing the brief and Enter there
            // would pick its highlighted answer, which may be "No, exit" (A52).
            if painted && looks_like_menu(&screen) {
                return Ok(Ready::Blocked(String::from(UNKNOWN_MENU)));
            }
            if named && painted && host_reports && host_is_up(mux, pane) {
                return Ok(Ready::Ready(ReadyBy::HostStatus));
            }
            return Err(not_ready_reason(mux, pane, readiness, host_reports, wait));
        }
        std::thread::sleep(READY_POLL.min(wait - waited));
    }
}

/// The prompt name a delivery reports for a menu no pattern named.
pub const UNKNOWN_MENU: &str = "start-up menu";

/// How many lines at the bottom of a pane the menu check reads.
const MENU_LINES: usize = 15;

/// Whether the bottom of a screen is a menu waiting for a choice: at least two
/// numbered options (`1. Yes`, `2) No`), one of them highlighted with the `❯`
/// or `>` marker the agent CLIs draw a selection with.
///
/// It is the shape of a dialog, not its words, so a prompt whose wording
/// changed in a newer build is still recognised.
pub fn looks_like_menu(screen: &str) -> bool {
    let lines: Vec<&str> = screen
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let tail = &lines[lines.len().saturating_sub(MENU_LINES)..];
    let mut options = 0;
    let mut highlighted = false;
    for line in tail {
        let trimmed = line
            .trim_start()
            .trim_start_matches(['│', '┃', '|'])
            .trim_start();
        let (marked, rest) = match trimmed
            .strip_prefix('\u{276f}')
            .or_else(|| trimmed.strip_prefix('>'))
        {
            Some(rest) => (true, rest.trim_start()),
            None => (false, trimmed),
        };
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let numbered = digits > 0
            && rest[digits..].starts_with(['.', ')'])
            && rest[digits + 1..].starts_with(' ')
            && !rest[digits + 1..].trim().is_empty();
        if numbered {
            options += 1;
            highlighted |= marked;
        }
    }
    (options >= 2 && highlighted) || unnumbered_menu(tail)
}

/// An unnumbered menu (A52): a line led by a highlight marker (`❯`, `>`) that
/// carries text, with another short option lined up under that text. A bare
/// `> ` input line has no text and no peer, so it is never one.
fn unnumbered_menu(tail: &[&str]) -> bool {
    let cells: Vec<(usize, &str, bool)> = tail
        .iter()
        .map(|line| {
            let framed = line.trim_start().starts_with(['│', '┃', '|']);
            let body = if framed {
                line.trim_start().trim_start_matches(['│', '┃', '|'])
            } else {
                &line[..]
            }
            .trim_end_matches(['│', '┃', '|']);
            let indent = body.len() - body.trim_start().len();
            let text = body.trim();
            let marked = text.starts_with('\u{276f}') || text.starts_with("> ");
            (indent, text, marked)
        })
        .collect();
    cells
        .iter()
        .enumerate()
        .any(|(at, &(indent, text, marked))| {
            // The input box is never a menu, typed into or not: its line sits
            // against a border rule, and the line lined up under it is the
            // footer or hint, not an option.
            if marked
                && (at > 0 && is_rule(cells[at - 1].1)
                    || cells.get(at + 1).is_some_and(|c| is_rule(c.1)))
            {
                return false;
            }
            let rest = text
                .strip_prefix('\u{276f}')
                .or_else(|| text.strip_prefix('>'))
                .map_or("", str::trim);
            marked
                && !rest.is_empty()
                && cells.iter().any(|&(i, t, m)| {
                    !m && i == indent + 2
                        && !t.is_empty()
                        && t.chars().count() <= 60
                        && !is_footer_hint(t)
                })
        })
}

/// A border line of an input box: only box-drawing rule or corner characters.
fn is_rule(text: &str) -> bool {
    text.chars().count() >= 3
        && text
            .chars()
            .all(|c| matches!(c, '─' | '━' | '╭' | '╮' | '╰' | '╯' | '│' | '┃' | '-' | '═'))
}

/// A footer or hint line under an input box, never a menu option.
fn is_footer_hint(text: &str) -> bool {
    text.starts_with('\u{23f5}')
        || text.starts_with("? for shortcuts")
        || text.starts_with("esc to ")
}

/// Whether the host reports an agent in `pane` at all: any state but
/// [`AgentState::Unknown`], and not one that says the process has ended.
fn host_is_up(mux: &dyn Host, pane: &PaneId) -> bool {
    matches!(
        mux.agent_state(pane),
        Ok(AgentState::Working | AgentState::Idle | AgentState::Blocked)
    )
}

/// What the pane's screen says about readiness: the program's own ready line.
///
/// `Some(ReadyBy::ReadyLine)` the first time one of the harness's lines is on
/// the screen. A file that names no line has no screen evidence to give, so the
/// answer is `None` on every poll — a pane with text on it is not a claim that
/// its program is taking turns, and the empty screen of a program that has not
/// started and the error message of one that crashed look the same to a screen
/// read.
fn screen_ready(mux: &dyn Host, pane: &PaneId, lines: &[String]) -> Option<ReadyBy> {
    if lines.is_empty() {
        return None;
    }
    let screen = mux.read(pane, READY_LINES).ok()?.to_lowercase();
    lines
        .iter()
        .any(|line| shows_line(&screen, &line.to_lowercase()))
        .then_some(ReadyBy::ReadyLine)
}

/// The ready lines of a program that starts with its brief already in context.
///
/// A reviewer's brief is a system prompt, so the context share in pi's footer
/// is above zero from the first frame (`2.4%/200k`, never `0.0%/`): waiting for
/// the zero share never sees the footer, and the kickoff is reported lost while
/// the reviewer is up. The leading `0.0` becomes the `#` wildcard of
/// [`shows_line`], which stands for any number.
pub fn lines_with_brief_in_context(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| match line.strip_prefix("0.0") {
            Some(rest) => format!("#{rest}"),
            None => line.clone(),
        })
        .collect()
}

/// Whether `screen` shows `line` starting at a word boundary: pi's `0.0%/`
/// is a substring of `10.0%/`, which is a session already in use, not one that
/// just started (A44).
///
/// A `#` in `line` stands for one number (digits and dots), so `#%/` shows any
/// context share.
fn shows_line(screen: &str, line: &str) -> bool {
    if line.is_empty() {
        return false;
    }
    let Some((prefix, suffix)) = line.split_once('#') else {
        return shows_literal(screen, line);
    };
    let mut from = 0;
    while let Some(offset) = screen[from..].find(suffix) {
        let at = from + offset;
        from = at + suffix.len().max(1);
        let head = &screen[..at];
        let number = head
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .count();
        if number == 0 || !head[head.len() - number..].contains(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let Some(before) = head[..head.len() - number].strip_suffix(prefix) else {
            continue;
        };
        if !before
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '.')
        {
            return true;
        }
    }
    false
}

/// [`shows_line`] for a line with no wildcard.
fn shows_literal(screen: &str, line: &str) -> bool {
    let mut from = 0;
    while let Some(offset) = screen[from..].find(line) {
        let at = from + offset;
        let before = screen[..at].chars().next_back();
        if !before.is_some_and(|c| c.is_alphanumeric() || c == '.') {
            return true;
        }
        from = at + line.len();
    }
    false
}

/// Refuses a launch whose brief travels as a file that is not there.
///
/// pi's `--append-system-prompt` reads the value as a file when it names one
/// and appends it as *text* otherwise, so a missing or relative path starts
/// the program with a path for a brief and the delivery still looks done
/// (A44). Checked after the brief is written and before the program starts.
pub fn check_brief_file(template: Option<&[String]>, path: &std::path::Path) -> Result<(), String> {
    let Some(template) = template else {
        return Ok(());
    };
    if !template.iter().any(|arg| arg.contains("{prompt_file}")) {
        return Ok(());
    }
    if !path.is_absolute() {
        return Err(format!(
            "the brief {} is not an absolute path, so the program would read the path as its brief",
            path.display()
        ));
    }
    if !path.is_file() {
        return Err(format!(
            "the brief {} is missing, so the program would read the path as its brief",
            path.display()
        ));
    }
    Ok(())
}

/// The reason a wait that never saw a ready program gives the human.
///
/// It names what was waited for, because the two failures are different: a
/// program the host reports and never did is a CLI that did not start, and one
/// whose ready line never appeared is a CLI that started and never drew its
/// prompt — a login screen or a crash, which the human has to look at.
fn not_ready_reason(
    mux: &dyn Host,
    pane: &PaneId,
    readiness: &Readiness<'_>,
    host_reports: bool,
    wait: Duration,
) -> String {
    let millis = wait.as_millis();
    if host_reports {
        return format!("the agent was not detected within {millis} ms");
    }
    let blank = mux
        .read(pane, READY_LINES)
        .map(|screen| screen.trim().is_empty())
        .unwrap_or(true);
    if blank {
        return format!("the program drew nothing within {millis} ms: it may not have started");
    }
    if readiness.lines.is_empty() {
        return format!(
            "the host cannot report this program and its harness names no ready line, so \
             nothing could say it was up within {millis} ms"
        );
    }
    let what = readiness.lines.first().map_or_else(
        || "the ready line".to_string(),
        |line| format!("its \"{line}\" line"),
    );
    format!("{what} never showed within {millis} ms: look at the tab, it may be asking something")
}

/// The name of the first blocking prompt the pane's screen is showing, if any.
///
/// The watchdog asks the same question of the orchestrator's pane before it
/// types a notice: a CLI waiting on its own prompt reads the next line as the
/// answer to that prompt.
///
/// `Some` means a pattern actually matched, and is the only answer that counts
/// as blocked. A screen the host handed over with no prompt on it (the normal
/// case), a screen that cannot be read at all, and a spec with no patterns are
/// every one of them `None`: a pane with nothing waiting on it is a pane a
/// brief or a notice may be typed into. The return type says that much, because
/// a `Result` let "the host answered" read like "a prompt is waiting".
///
/// The match is case-insensitive, like [`shprd_agents::spec::HarnessSpec::dry_patterns`],
/// and reads only the last [`BLOCKING_PROMPT_LINES`] lines: a prompt still
/// waiting is on screen, and the scrollback above it may mention one long gone.
pub(crate) fn blocking_prompt(
    mux: &dyn Host,
    pane: &PaneId,
    patterns: &[BlockingPrompt],
) -> Option<String> {
    showing_prompt(mux, pane, patterns).map(|pattern| pattern.name.clone())
}

/// The key that moves a menu dialog toward `choice`: Enter when the highlighted
/// line (the one with the `❯` or `>` marker) already names it, Down otherwise.
///
/// Claude Code's folder-trust dialog opens on "No, exit" in current builds and
/// on "Yes" in older ones, so the key is chosen from the screen, never assumed.
/// `None` when no line is highlighted, which is a dialog shprd cannot read.
fn key_for_choice(mux: &dyn Host, pane: &PaneId, choice: &str) -> Option<Key> {
    // `key:esc` answers a dialog that has no line to choose (Claude's
    // Autocompact dialog): Esc keeps what is set and closes it.
    if choice.trim().eq_ignore_ascii_case("key:esc") {
        return Some(Key::Esc);
    }
    let screen = mux.read(pane, BLOCKING_PROMPT_LINES).ok()?.to_lowercase();
    let choice = choice.to_lowercase();
    let marked = screen.lines().find(|line| {
        let line = line.trim_start();
        line.starts_with('\u{276f}') || line.starts_with('>')
    })?;
    Some(if marked.contains(&choice) {
        Key::Enter
    } else {
        Key::Down
    })
}

/// The first of `patterns` the pane's screen is showing, whole, so a caller that
/// may answer it can read its `answer`.
fn showing_prompt<'p>(
    mux: &dyn Host,
    pane: &PaneId,
    patterns: &'p [BlockingPrompt],
) -> Option<&'p BlockingPrompt> {
    if patterns.is_empty() {
        return None;
    }
    let screen = mux.read(pane, BLOCKING_PROMPT_LINES).ok()?;
    patterns.iter().find(|prompt| {
        // A prompt with its own window reads only the last lines of what the
        // host handed over, so a quote higher up in scrollback is not the dialog.
        let rows: Vec<&str> = screen.lines().collect();
        let shown = prompt
            .lines
            .map_or(&rows[..], |n| &rows[rows.len().saturating_sub(n)..]);
        let text = shown.join("\n").to_lowercase();
        std::iter::once(&prompt.pattern)
            .chain(prompt.also.iter())
            .all(|needle| text.contains(&needle.to_lowercase()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use shprd_agents::spec::LaunchSpec;

    fn launch() -> LaunchSpec {
        LaunchSpec {
            interactive: vec!["claude".to_string()],
            model_args: vec!["--model".to_string(), "{model}".to_string()],
            effort_args: None,
            auto_approve: None,
            reviewer_args: None,
            system_prompt_args: None,
            resume_args: None,
            verified: true,
        }
    }

    #[test]
    fn a_model_renders_its_flags() {
        let launch = launch();
        let args = model_args(&launch, Some("claude-opus-5-5"));
        assert_eq!(args, ["--model".to_string(), "{model}".to_string()]);
    }

    #[test]
    fn no_model_renders_nothing() {
        let launch = launch();
        assert!(model_args(&launch, None).is_empty());
    }

    #[test]
    fn the_wait_comes_from_the_environment_with_a_default() {
        assert_eq!(parse_wait(Some("1500")), Duration::from_millis(1500));
        assert_eq!(parse_wait(Some(" 0 ")), Duration::ZERO);
        assert_eq!(parse_wait(None), DEFAULT_READY_WAIT);
        assert_eq!(parse_wait(Some("soon")), DEFAULT_READY_WAIT);
    }

    /// A one-tab workspace over `mux`, ready to have a brief typed into its root
    /// pane.
    fn with_pane(mux: shprd_mux::fake::FakeMux) -> (shprd_mux::fake::FakeMux, PaneId) {
        use shprd_mux::Host as _;
        let workspace =
            match mux.create_space("shprd \u{b7} repo", std::path::Path::new("/tmp/repo")) {
                Ok(workspace) => workspace,
                Err(error) => panic!("{error}"),
            };
        let tab = match mux.spawn(
            &workspace.id,
            "sh\u{b7}w1",
            &[],
            &[],
            std::path::Path::new("/tmp"),
        ) {
            Ok(tab) => tab,
            Err(error) => panic!("{error}"),
        };
        (mux, tab.root_pane)
    }

    /// [`with_pane`] over the default fake: every capability on.
    fn fixture() -> (shprd_mux::fake::FakeMux, PaneId) {
        with_pane(shprd_mux::fake::FakeMux::default())
    }

    fn prompts(mux: &shprd_mux::fake::FakeMux) -> Vec<String> {
        use shprd_mux::fake::Call;
        mux.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Write(_, text, _) => Some(text),
                _ => None,
            })
            .collect()
    }

    /// A readiness that needs nothing of the host: the program reports its own
    /// status, as `pi` does over OSC 7501.
    fn own_status() -> Readiness<'static> {
        Readiness {
            lines: &[],
            prompts: &[],
            own_status: true,
        }
    }

    /// A host that carries a plugin's report: herdr 0.9.5 has
    /// `pane.report-agent`, so a program whose only sources are plugins is
    /// reported here.
    fn reports_plugins() -> shprd_mux::fake::FakeMux {
        let mut caps = shprd_mux::Capabilities::all();
        caps.agent_reports = true;
        // The host's status is what says the agent is up: this fake reports an
        // idle agent for every pane, which is what `pane.report-agent` looks
        // like once the plugin has sent its first report.
        shprd_mux::fake::FakeMux::new(caps).with_ready_agent()
    }

    /// A host with a core that has no `pane.report_agent`: herdr-core 0.1.21,
    /// where a plugin's report goes nowhere.
    fn no_plugin_reports() -> shprd_mux::fake::FakeMux {
        let mut caps = shprd_mux::Capabilities::all();
        caps.agent_reports = false;
        shprd_mux::fake::FakeMux::new(caps)
    }

    #[test]
    fn a_brief_waits_for_a_late_agent_then_lands() {
        let (mux, pane) = fixture();
        // Not an agent for two polls, an idle agent from the third on.
        mux.set_state_after(&pane, 2, AgentState::Idle);
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &own_status(),
            Duration::from_secs(5),
        );
        assert_eq!(
            delivery,
            Delivery::Delivered {
                ready: ReadyBy::HostStatus
            }
        );
        assert_eq!(prompts(&mux), ["[from shprd] the brief".to_string()]);
    }

    #[test]
    fn an_agent_that_never_shows_up_is_a_warning_not_a_failure() {
        let (mux, pane) = fixture();
        // A zero wait: one poll, no sleep, and the agent is still undetected.
        let delivery = deliver_brief(&mux, &pane, "the brief", &own_status(), Duration::ZERO);
        assert_eq!(
            delivery.reason().as_deref(),
            Some("the agent was not detected within 0 ms")
        );
        assert!(
            matches!(delivery, Delivery::NotDelivered(_)),
            "{delivery:?}"
        );
        assert!(prompts(&mux).is_empty(), "nothing may be typed in");
    }

    /// The real Claude Code first-run text, as it appears on screen.
    fn trust_patterns() -> Vec<BlockingPrompt> {
        vec![BlockingPrompt {
            name: "folder trust".to_string(),
            pattern: "Is this a project you created or one you trust".to_string(),
            also: Vec::new(),
            lines: None,
            answer: None,
        }]
    }

    /// The shipped Antigravity spec's blocking prompts.
    fn agy_prompts() -> Vec<BlockingPrompt> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/harness/antigravity.toml");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{err}"));
        let spec: shprd_agents::spec::HarnessSpec =
            toml::from_str(&text).unwrap_or_else(|err| panic!("{err}"));
        spec.blocking_prompts
    }

    /// SHP-300: the screens of an unfinished agy first run are recognised, not
    /// waited on, and say what to do.
    #[test]
    fn an_unfinished_agy_first_run_is_reported_not_waited_on() {
        let patterns = agy_prompts();
        let lines = vec!["? for shortcuts".to_string()];
        for screen in [
            "Welcome to the Antigravity CLI.\nYou are currently not signed in.\n> Select login method",
            "Choose your color scheme:\n> 1. Dark\n  2. Light",
            "Do you trust the contents of this project?\n> Yes, I trust this folder\n  No, exit",
        ] {
            let (mux, pane) = fixture();
            mux.set_screen(&pane, screen);
            let delivery = deliver_brief(
                &mux,
                &pane,
                "the brief",
                &Readiness {
                    lines: &lines,
                    prompts: &patterns,
                    own_status: false,
                },
                Duration::from_secs(30),
            );
            assert_eq!(
                delivery,
                Delivery::Blocked {
                    prompt: FIRST_RUN_PROMPT.to_string()
                },
                "{screen}"
            );
            assert!(prompts(&mux).is_empty(), "nothing typed over {screen}");
            assert_eq!(
                delivery.blocked_action("antigravity").as_deref(),
                Some(
                    "Finish Antigravity's first run: open a terminal, run agy once, pick a color scheme and sign in, then resend the brief"
                )
            );
            assert_eq!(
                delivery.blocked_by("antigravity").as_deref(),
                Some(FIRST_RUN_FIX)
            );
        }
    }

    #[test]
    fn a_signed_in_agy_prompt_screen_is_not_a_first_run() {
        let (mux, pane) = fixture();
        mux.set_screen(
            &pane,
            "\u{2500}\u{2500}\u{2500}\u{2500}\n> \n\u{2500}\u{2500}\u{2500}\u{2500}\n> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)\n? for shortcuts      auto \u{b7} Gemini 4 Hydrogen \u{b7} high",
        );
        assert!(blocking_prompt(&mux, &pane, &agy_prompts()).is_none());
    }

    #[test]
    fn a_folder_trust_prompt_is_reported_at_once() {
        let (mux, pane) = fixture();
        mux.set_screen(
            &pane,
            "Is this a project you created or one you trust?\n  > 1. Yes, I trust\n    2. No",
        );
        let patterns = trust_patterns();
        let readiness = Readiness {
            lines: &[],
            prompts: &patterns,
            own_status: true,
        };
        let start = std::time::Instant::now();
        // The screen answers before the first poll finds no agent, and long
        // before the wait would run out.
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &readiness,
            Duration::from_secs(30),
        );
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the wait must not run out"
        );
        assert_eq!(
            delivery,
            Delivery::Blocked {
                prompt: "folder trust".to_string()
            }
        );
        assert_eq!(
            delivery.reason().as_deref(),
            Some(
                "waiting on its \"folder trust\" prompt: answer it in that tab, then resend the brief"
            )
        );
        assert!(
            prompts(&mux).is_empty(),
            "a prompt waiting on a human is never answered, and the brief is never typed over it"
        );
    }

    /// The folder-trust prompt with the answer shprd may give it.
    fn answerable_trust() -> Vec<BlockingPrompt> {
        let mut patterns = trust_patterns();
        patterns[0].answer = Some("Yes, I trust".to_string());
        patterns
    }

    #[test]
    fn an_answerable_trust_prompt_gets_enter_and_then_the_brief() {
        use shprd_mux::fake::Call;
        let (mux, pane) = fixture();
        mux.set_screen(&pane, "claude ready\n> ");
        mux.set_state(&pane, AgentState::Idle);
        mux.set_screen_after(
            &pane,
            2,
            "Is this a project you created or one you trust?\n  > 1. Yes, I trust",
        );
        let patterns = answerable_trust();
        let readiness = Readiness {
            lines: &[],
            prompts: &patterns,
            own_status: true,
        };
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &readiness,
            Duration::from_secs(10),
        );
        assert!(
            matches!(delivery, Delivery::Delivered { .. }),
            "{delivery:?}"
        );
        assert!(
            mux.calls()
                .iter()
                .any(|call| matches!(call, Call::Keys(_, keys) if keys == &[Key::Enter])),
            "Enter must have been pressed on the dialog"
        );
        assert_eq!(prompts(&mux), ["[from shprd] the brief".to_string()]);
    }

    #[test]
    fn a_trust_prompt_that_opens_on_no_is_moved_down_first() {
        use shprd_mux::fake::Call;
        let (mux, pane) = fixture();
        mux.set_screen(
            &pane,
            "Is this a project you created or one you trust?\n \u{276f} No, exit\n   Yes, I trust this folder",
        );
        let patterns = answerable_trust();
        let readiness = Readiness {
            lines: &[],
            prompts: &patterns,
            own_status: true,
        };
        let _ = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &readiness,
            Duration::from_secs(20),
        );
        let keys: Vec<Key> = mux
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Keys(_, keys) => Some(keys),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(keys.first(), Some(&Key::Down), "never Enter on No");
        assert!(!keys.contains(&Key::Enter));
    }

    #[test]
    fn a_trust_prompt_that_will_not_go_is_left_to_the_person() {
        let (mux, pane) = fixture();
        mux.set_screen(
            &pane,
            "Is this a project you created or one you trust?\n  > 1. Yes, I trust",
        );
        let patterns = answerable_trust();
        let readiness = Readiness {
            lines: &[],
            prompts: &patterns,
            own_status: true,
        };
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &readiness,
            Duration::from_secs(20),
        );
        assert_eq!(
            delivery,
            Delivery::Blocked {
                prompt: "folder trust".to_string()
            }
        );
        assert!(
            prompts(&mux).is_empty(),
            "the brief is never typed over a dialog"
        );
    }

    fn keys_sent(mux: &shprd_mux::fake::FakeMux) -> Vec<Key> {
        use shprd_mux::fake::Call;
        mux.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Keys(_, keys) => Some(keys),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn the_autocompact_dialog_is_closed_with_esc_before_the_kickoff() {
        // NA3. The dialog's layout is not captured from a live build, so this
        // is an unnumbered, unhighlighted dialog: no menu key can answer it.
        let (mux, pane) = fixture();
        mux.set_screen_after(
            &pane,
            1,
            "Autocompact\n\n  Apply the new threshold, or keep 1M context?\n  Apply     Keep 1M",
        );
        mux.set_screen(&pane, "claude ready\n> ");
        mux.set_state(&pane, AgentState::Idle);
        let patterns = vec![BlockingPrompt {
            name: "autocompact".to_string(),
            pattern: "autocompact".to_string(),
            also: Vec::new(),
            lines: None,
            answer: Some("key:Esc".to_string()),
        }];
        let readiness = Readiness {
            lines: &[],
            prompts: &patterns,
            own_status: true,
        };
        let delivery = deliver_brief(&mux, &pane, "the brief", &readiness, Duration::from_secs(5));
        assert_eq!(keys_sent(&mux), [Key::Esc]);
        assert!(
            matches!(delivery, Delivery::Delivered { .. }),
            "{delivery:?}"
        );
        assert_eq!(prompts(&mux), ["[from shprd] the brief".to_string()]);
    }

    const EMPTY_PROMPT: &str = "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\n\u{276f} Try \"fix lint errors\"\n\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\n  \u{23f5}\u{23f5} bypass permissions on (shift+tab to cycle)\n";
    const TYPED_PROMPT: &str = "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\n\u{276f} Start now: follow the brief in your system prompt.\n\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\n  \u{23f5}\u{23f5} bypass permissions on (shift+tab to cycle)\n";

    #[test]
    fn claude_input_box_is_never_a_menu() {
        assert!(!looks_like_menu(EMPTY_PROMPT));
        assert!(!looks_like_menu(TYPED_PROMPT));
        assert!(!looks_like_menu(
            "\u{256d}\u{2500}\u{2500}\u{2500}\u{256e}\n\u{2502} > Try \"x\" \u{2502}\n\u{2570}\u{2500}\u{2500}\u{2500}\u{256f}\n  ? for shortcuts\n"
        ));
        let real = include_str!("../../tests/fixtures/claude-autocompact.txt");
        assert!(looks_like_menu(real));
    }

    #[test]
    fn a_kickoff_left_in_claude_input_box_gets_enter_again() {
        let (mux, pane) = fixture();
        mux.set_screen(&pane, TYPED_PROMPT);
        mux.set_state(&pane, AgentState::Idle);
        let readiness = Readiness {
            lines: &[],
            prompts: &[],
            own_status: true,
        };
        let _ = deliver_brief(
            &mux,
            &pane,
            "Start now: follow the brief in your system prompt.",
            &readiness,
            Duration::from_secs(5),
        );
        assert!(keys_sent(&mux).contains(&Key::Enter));
    }

    /// The autocompact entry as `data/harness/claude.toml` ships it.
    fn autocompact_patterns() -> Vec<BlockingPrompt> {
        let text = include_str!("../../../../data/harness/claude.toml");
        toml::from_str::<shprd_agents::spec::HarnessSpec>(text)
            .map(|spec| spec.blocking_prompts)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.name == "autocompact")
            .collect()
    }

    #[test]
    fn a_transcript_quoting_esc_to_close_is_not_answered() {
        let (mux, pane) = fixture();
        mux.set_screen(
            &pane,
            "the footer reads Enter to confirm · Esc to close\nclaude ready\n> ",
        );
        mux.set_state(&pane, AgentState::Idle);
        let patterns = autocompact_patterns();
        assert_eq!(patterns.len(), 1);
        assert!(showing_prompt(&mux, &pane, &patterns).is_none());
        // Heading far above the footer (outside the 12-line window) is a quote too.
        let mut far = String::from("Autocompact now defaults to 400k tokens\n");
        far.push_str(&"filler\n".repeat(20));
        far.push_str("Enter to confirm · Esc to close\n");
        mux.set_screen(&pane, &far);
        assert!(showing_prompt(&mux, &pane, &patterns).is_none());
    }

    #[test]
    fn the_real_autocompact_dialog_is_answered_once() {
        let real = include_str!("../../tests/fixtures/claude-autocompact.txt");
        let (mux, pane) = fixture();
        mux.set_screen(&pane, real);
        let patterns = autocompact_patterns();
        assert!(showing_prompt(&mux, &pane, &patterns).is_some());
        // Esc closes it: the heading is gone, so nothing is answered again.
        mux.set_screen(&pane, "claude ready\n> Enter to confirm · Esc to close");
        assert!(showing_prompt(&mux, &pane, &patterns).is_none());
    }

    #[test]
    fn the_real_autocompact_screen_is_closed_with_esc() {
        // The dialog as captured from a live Claude Code (hc read).
        let real = include_str!("../../tests/fixtures/claude-autocompact.txt");
        let text = include_str!("../../../../data/harness/claude.toml");
        assert!(text.contains("pattern = \"Esc to close\""));
        assert!(text.contains("Autocompact now defaults to"));
        let (mux, pane) = fixture();
        mux.set_screen_after(&pane, 1, real);
        mux.set_screen(&pane, "claude ready\n> ");
        mux.set_state(&pane, AgentState::Idle);
        let patterns = autocompact_patterns();
        let readiness = Readiness {
            lines: &[],
            prompts: &patterns,
            own_status: true,
        };
        let delivery = deliver_brief(&mux, &pane, "the brief", &readiness, Duration::from_secs(5));
        assert_eq!(keys_sent(&mux), [Key::Esc]);
        assert!(
            matches!(delivery, Delivery::Delivered { .. }),
            "{delivery:?}"
        );
    }

    #[test]
    fn a_highlighted_menu_under_a_ready_line_is_not_typed_over() {
        // A52: the ready line is still visible above an unknown dialog.
        let (mux, pane) = fixture();
        mux.set_screen(&pane, "claude ready\nPick one\n\u{276f} Yes\n  No, exit");
        mux.set_state(&pane, AgentState::Idle);
        let lines = vec!["claude ready".to_string()];
        let readiness = Readiness {
            lines: &lines,
            prompts: &[],
            own_status: false,
        };
        let delivery = deliver_brief(&mux, &pane, "the brief", &readiness, Duration::from_secs(1));
        assert!(
            !matches!(delivery, Delivery::Delivered { .. }),
            "{delivery:?}"
        );
        assert!(prompts(&mux).is_empty());
    }

    #[test]
    fn a_kickoff_left_in_the_input_box_is_retried_then_reported() {
        // A44: the write returned but the program never submitted it.
        let (mux, pane) = fixture();
        mux.set_screen(&pane, "claude ready\n\u{2502} > please do the thing now");
        mux.set_state(&pane, AgentState::Idle);
        let readiness = Readiness {
            lines: &[],
            prompts: &[],
            own_status: true,
        };
        let delivery = deliver_brief(
            &mux,
            &pane,
            "please do the thing now",
            &readiness,
            Duration::from_secs(5),
        );
        assert!(
            matches!(delivery, Delivery::NotDelivered(_)),
            "{delivery:?}"
        );
        assert_eq!(keys_sent(&mux), [Key::Enter], "one retry, no more");
    }

    #[test]
    fn the_claude_harness_names_the_autocompact_dialog() {
        let text = include_str!("../../../../data/harness/claude.toml");
        assert!(text.contains("name = \"autocompact\""));
        assert!(text.contains("answer = \"key:Esc\""));
    }

    #[test]
    fn a_plain_screen_leaves_the_delivery_alone() {
        let (mux, pane) = fixture();
        mux.set_screen(&pane, "claude ready\n> ");
        mux.set_state(&pane, AgentState::Idle);
        let patterns = trust_patterns();
        let readiness = Readiness {
            lines: &[],
            prompts: &patterns,
            own_status: true,
        };
        let delivery = deliver_brief(&mux, &pane, "the brief", &readiness, Duration::from_secs(5));
        assert_eq!(
            delivery,
            Delivery::Delivered {
                ready: ReadyBy::HostStatus
            }
        );
        assert_eq!(prompts(&mux), ["[from shprd] the brief".to_string()]);
    }

    // ---- the three readiness paths, one test each ----

    /// The real opencode pane, as its TUI draws it once it can take a turn.
    fn opencode_screen() -> &'static str {
        "                                 ┃\n\
         \u{2503}  Ask anything\u{2026} \"Fix broken tests\"\n\
         \u{2503}\n\
         \u{2503}  Build \u{b7} DeepSeek V4.1 Flash Free OpenCode\n"
    }

    /// What a pane shows while the TUI is still painting.
    fn painting_screen() -> &'static str {
        "\u{2584}\n\u{2588}\u{2580}\u{2580}\u{2588} \u{2588}\u{2580}\u{2580}\u{2588}"
    }

    /// opencode's readiness: no source of its own, and the TUI's own ready line.
    fn opencode_readiness(lines: &[String]) -> Readiness<'_> {
        Readiness {
            lines,
            prompts: &[],
            own_status: false,
        }
    }

    #[test]
    fn a_program_the_host_cannot_report_is_ready_when_its_own_line_is_on_screen() {
        // The bug the M10 gate found: a core without `pane.report_agent` makes
        // opencode's plugin a no-op, so `agent_state` stays Unknown for ever and
        // the brief used to time out into a warning. The TUI's own line is what
        // says it is up.
        let mux = no_plugin_reports();
        let (mux, pane) = with_pane(mux);
        mux.set_screen(&pane, opencode_screen());
        let lines: Vec<String> = vec!["Ask anything".to_string()];
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &opencode_readiness(&lines),
            Duration::from_secs(5),
        );
        assert_eq!(
            delivery,
            Delivery::Delivered {
                ready: ReadyBy::ReadyLine
            },
            "the ready line is what delivers the brief"
        );
        assert_eq!(prompts(&mux), ["[from shprd] the brief".to_string()]);
    }

    #[test]
    fn a_program_the_host_cannot_report_waits_while_its_tui_is_still_painting() {
        // The line has not been drawn yet, so the brief must not be typed into a
        // pane that is not reading. A zero wait is one poll: nothing arrives.
        let mux = no_plugin_reports();
        let (mux, pane) = with_pane(mux);
        mux.set_screen(&pane, painting_screen());
        let lines: Vec<String> = vec!["Ask anything".to_string()];
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &opencode_readiness(&lines),
            Duration::ZERO,
        );
        assert!(
            matches!(delivery, Delivery::NotDelivered(_)),
            "{delivery:?}"
        );
        assert_eq!(
            delivery.reason().as_deref(),
            Some(
                "its \"Ask anything\" line never showed within 0 ms: look at the tab, it may be \
                 asking something"
            )
        );
        assert!(prompts(&mux).is_empty(), "nothing may be typed in yet");
    }

    #[test]
    fn the_ready_line_lands_once_the_tui_finishes_painting() {
        // The same bug, waited out: the first polls see only paint, and once the
        // prompt is drawn the brief goes in.
        let mux = no_plugin_reports();
        let (mux, pane) = with_pane(mux);
        // Three reads see paint, and the read after them sees the prompt: a TUI
        // that is painting when the wait starts and can take a turn a poll later.
        mux.set_screen(&pane, opencode_screen());
        mux.set_screen_after(&pane, 3, painting_screen());
        let lines: Vec<String> = vec!["Ask anything".to_string()];
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &opencode_readiness(&lines),
            Duration::from_secs(10),
        );
        assert_eq!(
            delivery,
            Delivery::Delivered {
                ready: ReadyBy::ReadyLine
            }
        );
        assert_eq!(prompts(&mux), ["[from shprd] the brief".to_string()]);
    }

    #[test]
    fn a_harness_that_names_no_ready_line_is_never_rushed_into_a_painted_pane() {
        // A pane with text on it is not evidence that a program is taking
        // turns: a CLI that crashed on start-up leaves its error message there,
        // and typing a brief into it would be reported as delivered with no
        // warning. A file that names no ready line says nothing shprd can check
        // on a host that cannot report, so nothing is typed and the launch says
        // why.
        let mux = no_plugin_reports();
        let (mux, pane) = with_pane(mux);
        // Something painted: a crash's error line looks just like a TUI.
        mux.set_screen(&pane, "Error: could not read config.json");
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &Readiness {
                lines: &[],
                prompts: &[],
                own_status: false,
            },
            Duration::from_millis(700),
        );
        assert!(
            matches!(delivery, Delivery::NotDelivered(_)),
            "a painted pane with no named line must never be delivered into: {delivery:?}"
        );
        assert_eq!(
            delivery.reason().as_deref(),
            Some(
                "the host cannot report this program and its harness names no ready line, so \
                 nothing could say it was up within 700 ms"
            )
        );
        assert!(prompts(&mux).is_empty(), "nothing may be typed in");
    }

    #[test]
    fn a_pane_that_never_painted_anything_is_a_start_failure_not_a_ready_screen() {
        // Nothing on the screen at all: the real "the CLI did not start", and the
        // reason says that rather than naming a line the file does not have.
        let mux = no_plugin_reports();
        let (mux, pane) = with_pane(mux);
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &Readiness {
                lines: &[],
                prompts: &[],
                own_status: false,
            },
            Duration::ZERO,
        );
        assert_eq!(
            delivery.reason().as_deref(),
            Some("the program drew nothing within 0 ms: it may not have started")
        );
        assert!(prompts(&mux).is_empty(), "nothing may be typed in");
    }

    #[test]
    fn a_program_that_reports_itself_is_ready_on_its_own_word() {
        // `pi` answers the 7501 query itself, so a host status about it is the
        // program's own word. A ready line the file also names is not waited for:
        // a resumed session whose footer moved must not cost the run its agent.
        let (mux, pane) = fixture();
        mux.set_state(&pane, AgentState::Idle);
        // Its screen shows neither the ready line nor anything the file names.
        mux.set_screen(&pane, "a resumed pi session with a moved footer");
        let lines: Vec<String> = vec!["0.0%/".to_string()];
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &Readiness {
                lines: &lines,
                prompts: &[],
                own_status: true,
            },
            Duration::from_secs(5),
        );
        assert_eq!(
            delivery,
            Delivery::Delivered {
                ready: ReadyBy::HostStatus
            }
        );
    }

    #[test]
    fn a_named_ready_line_is_the_evidence_even_when_the_host_could_report() {
        // The host's word is not enough on its own: herdr detects opencode the
        // moment the process starts and calls it `idle` while its TUI is still
        // painting, and a brief typed then is pasted into a program not yet
        // reading. So the program's own line wins wherever the file names one.
        let mux = reports_plugins();
        let (mux, pane) = with_pane(mux);
        mux.set_screen(&pane, opencode_screen());
        let lines: Vec<String> = vec!["Ask anything".to_string()];
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &opencode_readiness(&lines),
            Duration::from_secs(5),
        );
        assert_eq!(
            delivery,
            Delivery::Delivered {
                ready: ReadyBy::ReadyLine
            }
        );
    }

    #[test]
    fn a_host_that_carries_plugin_reports_delivers_a_program_with_no_ready_line() {
        // A program whose file names no line, on a host that does report it:
        // the status is the only evidence there is, and it delivers.
        let mux = reports_plugins();
        let (mux, pane) = with_pane(mux);
        mux.set_screen(&pane, opencode_screen());
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &Readiness {
                lines: &[],
                prompts: &[],
                own_status: false,
            },
            Duration::from_secs(5),
        );
        assert_eq!(
            delivery,
            Delivery::Delivered {
                ready: ReadyBy::HostStatus
            }
        );
    }

    #[test]
    fn a_ready_line_that_never_shows_still_ends_in_the_hosts_word() {
        // A newer build that reworded its prompt must not cost the run its
        // agent: when the wait runs out and the host does report an agent in a
        // painted pane, the brief goes in after all.
        let mux = reports_plugins();
        let (mux, pane) = with_pane(mux);
        // A painted pane whose wording is not the one the file names.
        mux.set_screen(&pane, "a TUI, painted, with different words");
        let lines: Vec<String> = vec!["Ask anything".to_string()];
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &opencode_readiness(&lines),
            Duration::ZERO,
        );
        assert_eq!(
            delivery,
            Delivery::Delivered {
                ready: ReadyBy::HostStatus
            },
            "the host's own word is the last resort rather than a lost brief"
        );
        assert_eq!(prompts(&mux), ["[from shprd] the brief".to_string()]);
    }

    #[test]
    fn a_host_without_agent_state_falls_back_to_the_ready_line() {
        // The capability flags are the host's own answer, and they win over the
        // harness: a host that says it cannot report state cannot report this
        // program either, whatever its file claims.
        let mut caps = shprd_mux::Capabilities::all();
        caps.agent_state = false;
        caps.agent_reports = false;
        let mux = shprd_mux::fake::FakeMux::new(caps);
        let (mux, pane) = with_pane(mux);
        mux.set_screen(&pane, opencode_screen());
        let lines: Vec<String> = vec!["Ask anything".to_string()];
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &Readiness {
                lines: &lines,
                prompts: &[],
                own_status: true,
            },
            Duration::from_secs(5),
        );
        assert_eq!(
            delivery,
            Delivery::Delivered {
                ready: ReadyBy::ReadyLine
            }
        );
    }

    #[test]
    fn a_blocking_prompt_wins_over_a_ready_line() {
        // A TUI that is up but asking its own question must never be typed over,
        // even when its ready line is also on screen.
        let mux = no_plugin_reports();
        let (mux, pane) = with_pane(mux);
        mux.set_screen(
            &pane,
            "Ask anything\nIs this a project you created or one you trust?",
        );
        let patterns = trust_patterns();
        let lines: Vec<String> = vec!["Ask anything".to_string()];
        let delivery = deliver_brief(
            &mux,
            &pane,
            "the brief",
            &Readiness {
                lines: &lines,
                prompts: &patterns,
                own_status: false,
            },
            Duration::from_secs(30),
        );
        assert_eq!(
            delivery,
            Delivery::Blocked {
                prompt: "folder trust".to_string()
            }
        );
        assert!(
            prompts(&mux).is_empty(),
            "nothing may be typed over a prompt"
        );
    }

    #[test]
    fn a_program_that_reports_itself_still_waits_for_its_ready_line() {
        // A44: pi says `idle` while it is still drawing; the kickoff waits for
        // its footer, and `10.0%/` (a session in use) is not `0.0%/`.
        let (mux, pane) = fixture();
        mux.set_state(&pane, AgentState::Idle);
        // The first three reads show a footer that only looks like the ready
        // line; the one after them shows the fresh session's.
        mux.set_screen(&pane, "pi\n0.0%/1.0M (auto)   (Command Code) deepseek");
        mux.set_screen_after(&pane, 3, "pi\n10.0%/1.0M (auto)   (Command Code) deepseek");
        let lines = vec!["0.0%/".to_string()];
        let readiness = Readiness {
            lines: &lines,
            prompts: &[],
            own_status: true,
        };
        let delivery = deliver_brief(&mux, &pane, "go", &readiness, Duration::from_secs(10));
        assert!(
            matches!(delivery, Delivery::Delivered { .. }),
            "{delivery:?}"
        );
        let reads_before_write = mux
            .calls()
            .into_iter()
            .take_while(|call| !matches!(call, shprd_mux::fake::Call::Write(..)))
            .filter(|call| matches!(call, shprd_mux::fake::Call::Read(..)))
            .count();
        assert!(reads_before_write >= 3, "typed before the line showed");
        assert!(!shows_line("x 10.0%/1m", "0.0%/"));
        assert!(shows_line("x 0.0%/1m", "0.0%/"));
        assert!(shows_line("0.0%/1m", "0.0%/"));
    }

    #[test]
    fn a_reviewer_whose_footer_shows_a_used_share_is_ready() {
        // A pi reviewer carries its brief as a system prompt, so its fresh
        // footer reads `2.4%/200k`, not `0.0%/`: it is ready, not undetected.
        // The host has not detected the agent (a slow start), so the footer is
        // the only evidence there is.
        let (mux, pane) = fixture();
        mux.set_state(&pane, AgentState::Unknown);
        mux.set_screen(&pane, "pi\n2.4%/200k (auto)   glm-5");
        let readiness_lines = |lines: &[String]| {
            let lines = lines.to_vec();
            deliver_brief(
                &mux,
                &pane,
                "go",
                &Readiness {
                    lines: &lines,
                    prompts: &[],
                    own_status: true,
                },
                Duration::from_millis(300),
            )
        };
        let plain = vec!["0.0%/".to_string()];
        assert!(
            matches!(readiness_lines(&plain), Delivery::NotDelivered(_)),
            "the zero share never shows"
        );
        let delivery = readiness_lines(&lines_with_brief_in_context(&plain));
        assert!(
            matches!(delivery, Delivery::Delivered { .. }),
            "{delivery:?}"
        );
    }

    #[test]
    fn the_number_wildcard_shows_any_context_share() {
        let lines = lines_with_brief_in_context(&["0.0%/".to_string()]);
        assert_eq!(lines, vec!["#%/".to_string()]);
        assert!(shows_line("x 2.4%/200k (auto)", "#%/"));
        assert!(shows_line("0.0%/1m", "#%/"));
        assert!(shows_line("12%/1m", "#%/"));
        assert!(!shows_line("x %/1m", "#%/"));
        assert!(!shows_line("x a1.0%/1m", "#%/"));
        assert!(!shows_line("a 100 percent", "#%/"));
        assert_eq!(
            lines_with_brief_in_context(&["Ask anything".to_string()]),
            vec!["Ask anything".to_string()]
        );
    }

    #[test]
    fn a_menu_no_pattern_knew_is_never_typed_over() {
        // A52: a reworded folder-trust dialog, after the wait ran out on a
        // host that reports the agent.
        let (mux, pane) = fixture();
        mux.set_state(&pane, AgentState::Idle);
        mux.set_screen(
            &pane,
            "Do you trust the files in this folder?\n \u{276f} 1. No, exit\n   2. Yes, proceed\n",
        );
        let lines = vec!["? for shortcuts".to_string()];
        let readiness = Readiness {
            lines: &lines,
            prompts: &[],
            own_status: false,
        };
        let delivery = deliver_brief(&mux, &pane, "the brief", &readiness, Duration::ZERO);
        assert_eq!(
            delivery,
            Delivery::Blocked {
                prompt: UNKNOWN_MENU.to_string()
            }
        );
        assert!(prompts(&mux).is_empty());
        assert!(looks_like_menu("│ > 1. Yes\n│   2. No"));
        assert!(!looks_like_menu("1. first step\n2. second step\ndone"));
        assert!(!looks_like_menu("> 1. only one option"));
        // A52: unnumbered, highlighted menu; a bare input line is not one.
        assert!(looks_like_menu(
            "Trust this folder?\n\u{276f} Yes, trust\n  No, exit"
        ));
        assert!(!looks_like_menu("\u{2502} > \n  ? for shortcuts"));
        assert!(!looks_like_menu("done\n> "));
    }

    #[test]
    fn a_brief_file_that_is_not_there_is_refused() {
        let template = vec![
            "--append-system-prompt".to_string(),
            "{prompt_file}".to_string(),
        ];
        let dir = tempfile::tempdir().unwrap_or_else(|err| panic!("temp dir: {err}"));
        let brief = dir.path().join("T1-a1.md");
        assert!(
            check_brief_file(Some(&template), &brief).is_err(),
            "missing"
        );
        std::fs::write(&brief, "the brief").unwrap_or_else(|err| panic!("write: {err}"));
        assert!(check_brief_file(Some(&template), &brief).is_ok());
        assert!(
            check_brief_file(Some(&template), std::path::Path::new("T1-a1.md")).is_err(),
            "relative"
        );
        // A program that takes the brief typed, or as text, has no file to check.
        assert!(check_brief_file(None, std::path::Path::new("nope")).is_ok());
        let text = vec!["--system-prompt".to_string(), "{prompt}".to_string()];
        assert!(check_brief_file(Some(&text), std::path::Path::new("nope")).is_ok());
    }
}
