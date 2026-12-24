//! The view model: one pure fold from the board and its change feed into the
//! rows a panel draws.
//!
//! Nothing here does I/O. [`SnapshotDto`] (`GET /api/state`), the socket's
//! [`ChangeDto`] notices, the worker's word that the service is gone and a
//! `now_ms` are the whole input, so every rule below is tested against fixtures
//! and a clock the test sets. The live arm that fetches both lives in
//! [`crate::feed`].
//!
//! The words, the glyphs, the tones and the grouping are the Herdr desktop
//! mods' (`host/herdr-desktop/mods/lib/tokens.js` and `board.js`), so the
//! terminal panels and the window never disagree about what a task is doing.
//! The service derives a task's word itself, so this fold shows
//! `derived.status`, `derived.need` and `derived.reason` as they arrive and
//! never invents a ninth word.

use shprd_api::dto::{
    AskDto, ChangeDto, DerivedStatusDto, IntegrationPrDto, LastTickDto, NeedDto, NeedKindDto,
    RunDto, SnapshotDto, TaskDto, TaskStatusDto,
};

/// How long a service may go unheard before the board calls it stale.
///
/// The service pings a quiet socket every ten seconds and a snapshot is fetched
/// on every change, so half a minute of silence is a dead connection, not an
/// idle run. A stale board reads *service away* and the worker reconnects.
pub const STALE_AFTER_MS: u64 = 30_000;

/// How many characters a row's second line keeps (the mods' `LINE_MAX`).
pub const LINE_MAX: usize = 40;

/// How many characters the engine's own "Waiting: …" line keeps.
pub const WAITING_MAX: usize = 120;

/// The eight words in the order a panel groups them: what needs the person
/// first, then what moves, then what waits, then what is over.
pub const ORDER: [DerivedStatusDto; 8] = [
    DerivedStatusDto::NeedsYou,
    DerivedStatusDto::Ready,
    DerivedStatusDto::Working,
    DerivedStatusDto::Merging,
    DerivedStatusDto::Queued,
    DerivedStatusDto::Scheduled,
    DerivedStatusDto::ToDo,
    DerivedStatusDto::Done,
];

/// The tone a row is drawn in, from the mods' status colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// To do, scheduled and queued: a row that is not moving.
    Dim,
    /// An agent is on it.
    Blue,
    /// Waiting on a person, or a card that needs a decision.
    Waiting,
    /// Ready to land, landing, or done.
    Green,
    /// A failed attempt or a provider that gave up.
    Failed,
}

/// Whether the picture on screen can be trusted.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Link {
    /// Nothing has been heard from a service yet.
    #[default]
    Connecting,
    /// A snapshot is fresh and the change feed is up.
    Live,
    /// The service is gone, or went quiet long enough to count as gone.
    Away {
        /// Why, in one line for the banner.
        reason: String,
        /// When it was noticed, ms since the Unix epoch.
        since_ms: u64,
    },
}

impl Link {
    /// Whether the board can be drawn as it is.
    pub fn is_live(&self) -> bool {
        matches!(self, Self::Live)
    }

    /// The banner line: none while the board is live.
    pub fn notice(&self, now_ms: u64) -> Option<String> {
        match self {
            Self::Live => None,
            Self::Connecting => Some("connecting to the service…".to_owned()),
            Self::Away { reason, since_ms } => {
                let for_secs = now_ms.saturating_sub(*since_ms) / 1000;
                Some(format!(
                    "service away · {reason} · reconnecting ({for_secs}s)"
                ))
            }
        }
    }
}

/// Whether `ask` still waits for an answer at `now_ms`.
///
/// The service drops an expired ask at read time but writes no event when one
/// expires, so a screen that only refetches on a notice would keep the card;
/// every place that draws or answers an ask asks this first.
pub fn ask_is_open(ask: &AskDto, now_ms: u64) -> bool {
    ask.expires_at_ms.is_none_or(|until| until > now_ms)
}

/// Milliseconds since the epoch, by the wall clock.
pub fn wall_clock_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// What the fake is asked to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// The screen is current.
    None,
    /// A change notice named events the board does not have: fetch `/api/state`.
    Refetch,
}

/// The counts a header or a badge shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Tasks waiting on the person, the integration pull request included.
    pub needs: u32,
    /// Tasks whose agent is at rest and said ready.
    pub ready: u32,
    /// Tasks whose agent is on them, or landing.
    pub working: u32,
    /// Tasks that are over.
    pub done: u32,
    /// Every live task, dropped ones excluded.
    pub total: u32,
    /// Asks still waiting for the person.
    pub open_asks: u32,
}

/// One task as a row draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRow {
    /// The task id, as the service hands it out.
    pub id: String,
    /// Its title.
    pub title: String,
    /// The word the row shows, from the service's `derived.status`.
    pub status: DerivedStatusDto,
    /// The word in a person's spelling (`Needs you`, `To do`).
    pub word: &'static str,
    /// The one cell a terminal uses for it, keeping the mods' order: a dot
    /// beats a wedge, a wedge beats a ring, a tick beats them all.
    pub glyph: char,
    /// The colour it is drawn in.
    pub tone: Tone,
    /// The row's second line, cut to [`LINE_MAX`].
    pub line: String,
    /// Whether the row is the person's (`derived.for_you`).
    pub for_you: bool,
    /// How far along its agent said it was, from 0 to 100.
    pub progress: Option<u8>,
    /// The tasks that must land first.
    pub deps: Vec<String>,
    /// The phase the Graph groups it under, when it has one.
    pub phase: Option<String>,
    /// Where the log has it, for the keys that only fit some states.
    pub lifecycle: TaskStatusDto,
    /// Repo-relative paths it may change.
    pub scope: Vec<String>,
    /// What must be true when it is done.
    pub acceptance: Vec<String>,
}

/// One group of the Tasks panel: a word, and the rows under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// The word the heading is grouped by.
    pub status: DerivedStatusDto,
    /// That word in a person's spelling.
    pub word: &'static str,
    /// Its rows, newest first.
    pub tasks: Vec<TaskRow>,
}

/// Everything a panel draws, rebuilt whenever the board or the link changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    /// Whether what is drawn can be trusted.
    pub link: Link,
    /// When the fold last ran, ms since the Unix epoch.
    pub now_ms: u64,
    /// The board's sequence, as the last snapshot named it.
    pub seq: u64,
    /// When the last snapshot arrived, ms since the Unix epoch.
    pub snapshot_at_ms: Option<u64>,
    /// The last log sequence the change feed named.
    pub feed_seq: u64,
    /// The run's identity, once it has started.
    pub run: Option<RunDto>,
    /// What the person can do about a board that cannot advance on its own.
    pub hint: Option<String>,
    /// What the last advance pass did.
    pub last_tick: Option<LastTickDto>,
    /// Whether the run has finished.
    pub finished: bool,
    /// The integration pull request, once every task has settled.
    pub integration_pr: Option<IntegrationPrDto>,
    /// Live tasks, grouped by word, in [`ORDER`].
    pub groups: Vec<Group>,
    /// What the header counts.
    pub counts: Counts,
    /// Everything waiting on a person, oldest first.
    pub needs: Vec<NeedDto>,
    /// Every ask still waiting, oldest first.
    pub asks: Vec<AskDto>,
    /// The service's one needs list, when it sends one: the panel draws its rows,
    /// so they and the badge's count are one thing.
    pub needs_you: Option<shprd_api::dto::NeedsYouDto>,
    /// The protected paths each task waiting on Accept changed without
    /// declaring them, by task id (`GET /api/tasks/{id}/changes`).
    pub protected: std::collections::BTreeMap<String, Vec<String>>,
}

/// The mutable side of the fold: the view, and what it has already fetched.
#[derive(Debug, Default)]
pub struct ViewModel {
    view: View,
    /// How far the board has been folded; a notice past it must be refetched.
    fetched_seq: u64,
    /// When the service was last heard from, ms since the Unix epoch.
    heard_ms: u64,
}

impl ViewModel {
    /// A model that has heard nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// What panels draw.
    pub fn view(&self) -> &View {
        &self.view
    }

    /// Folds `GET /api/state` in: the board, its counts and its link.
    pub fn snapshot(&mut self, snapshot: SnapshotDto, now_ms: u64) {
        self.fetched_seq = snapshot.seq;
        self.heard_ms = now_ms;
        self.view.link = Link::Live;
        self.view.now_ms = now_ms;
        self.view.snapshot_at_ms = Some(now_ms);
        self.view.seq = snapshot.seq;
        self.view.feed_seq = self.view.feed_seq.max(snapshot.seq);
        self.view.run = snapshot.run.clone();
        self.view.hint = snapshot.hint.clone();
        self.view.last_tick = snapshot.last_tick.clone();
        self.view.finished = snapshot.finished;
        self.view.integration_pr = snapshot.integration_pr.clone();
        self.view.needs = snapshot.needs.clone();
        self.view.asks = snapshot.asks.clone();
        self.view.needs_you = snapshot.needs_you.clone();
        self.fold_rows(&snapshot);
        // A flag belongs to a task still waiting on Accept; the feed re-reads it
        // after every snapshot.
        let view = &mut self.view;
        let groups = &view.groups;
        view.protected.retain(|id, _| {
            groups.iter().flat_map(|group| &group.tasks).any(|task| {
                &task.id == id && task.for_you && task.status == DerivedStatusDto::Ready
            })
        });
    }

    /// Folds one task's changes in: the protected paths its Accept will flag.
    pub fn changes(&mut self, changes: &shprd_api::dto::TaskChangesDto) {
        if changes.protected.is_empty() {
            self.view.protected.remove(&changes.task);
        } else {
            self.view
                .protected
                .insert(changes.task.clone(), changes.protected.clone());
        }
    }

    /// Folds the socket's hello in: the log's sequence where the service is now.
    ///
    /// The hello is not the board; the snapshot answers that. It only moves the
    /// watermark a change notice is compared against, and says the link is up.
    pub fn hello(&mut self, seq: u64, now_ms: u64) {
        self.heard_ms = now_ms;
        self.view.now_ms = now_ms;
        self.view.feed_seq = self.view.feed_seq.max(seq);
        if self.view.snapshot_at_ms.is_some() {
            self.view.link = Link::Live;
        }
    }

    /// Folds one change notice in: the events themselves, and whether the board
    /// is behind them.
    pub fn change(&mut self, change: ChangeDto, now_ms: u64) -> Effect {
        self.heard_ms = now_ms;
        self.view.now_ms = now_ms;
        self.view.feed_seq = self.view.feed_seq.max(change.seq);
        if self.view.snapshot_at_ms.is_some() {
            self.view.link = Link::Live;
        }
        if change.seq > self.fetched_seq {
            Effect::Refetch
        } else {
            Effect::None
        }
    }

    /// Notes that the socket is still answering, though it said nothing new.
    ///
    /// A ping is the service's own sign of life (`crates/shprd-server`), so it is
    /// what keeps a quiet run from reading as a dead service.
    pub fn heard(&mut self, now_ms: u64) {
        self.heard_ms = now_ms;
        self.view.now_ms = now_ms;
        if self.view.snapshot_at_ms.is_some() {
            self.view.link = Link::Live;
        }
    }

    /// Records that the service is gone, or would not answer, and why.
    ///
    /// The worker retries every couple of seconds and says so each time; the
    /// banner keeps the moment it first went away, so its age is the length of
    /// the outage rather than of the last attempt.
    pub fn away(&mut self, reason: impl Into<String>, now_ms: u64) {
        self.view.now_ms = now_ms;
        let since_ms = match self.view.link {
            Link::Away { since_ms, .. } => since_ms,
            _ => now_ms,
        };
        self.view.link = Link::Away {
            reason: reason.into(),
            since_ms,
        };
    }

    /// Moves the clock: a board that has gone quiet reads as a stale one.
    ///
    /// Nothing is called stale before the first time the fold has a clock of its
    /// own: a model that has just been made has not waited for anything yet.
    pub fn tick(&mut self, now_ms: u64) {
        self.view.now_ms = now_ms;
        if self.heard_ms == 0 {
            self.heard_ms = now_ms;
            return;
        }
        if matches!(self.view.link, Link::Away { .. }) {
            // Nothing new is known; the banner keeps its own age.
            return;
        }
        let quiet = now_ms.saturating_sub(self.heard_ms);
        if quiet < STALE_AFTER_MS {
            return;
        }
        let secs = quiet / 1000;
        let reason = if self.view.snapshot_at_ms.is_some() {
            format!("the service has not answered for {secs}s")
        } else {
            format!("no service answered for {secs}s")
        };
        self.away(reason, now_ms);
    }

    /// Rebuilds the rows, the groups and the counts from one snapshot.
    fn fold_rows(&mut self, snapshot: &SnapshotDto) {
        let mut sorted: Vec<&TaskDto> = snapshot.tasks.iter().filter(|task| live(task)).collect();
        sorted.sort_by(|left, right| {
            right
                .added_at_ms
                .cmp(&left.added_at_ms)
                .then_with(|| left.id.cmp(&right.id))
        });
        let mut groups: Vec<Group> = ORDER
            .iter()
            .map(|status| Group {
                status: *status,
                word: word(*status),
                tasks: Vec::new(),
            })
            .collect();
        let mut counts = Counts {
            open_asks: count_of(snapshot.asks.len()),
            ..Counts::default()
        };
        for task in sorted {
            counts.total += 1;
            let row = row_of(task);
            match row.status {
                DerivedStatusDto::NeedsYou if row.for_you => counts.needs += 1,
                DerivedStatusDto::NeedsYou => counts.working += 1,
                DerivedStatusDto::Ready => counts.ready += 1,
                DerivedStatusDto::Working | DerivedStatusDto::Merging => counts.working += 1,
                DerivedStatusDto::Done => counts.done += 1,
                _ => {}
            }
            if let Some(group) = groups.iter_mut().find(|group| group.status == row.status) {
                group.tasks.push(row);
            }
        }
        groups.retain(|group| !group.tasks.is_empty());
        // The integration pull request is the person's too.
        if snapshot.integration_pr.is_some() {
            counts.needs += 1;
        }
        // The service's own count, when it sends one: the same rule as its list.
        if let Some(needs_you) = &snapshot.needs_you {
            counts.needs = needs_you.count;
        }
        self.view.groups = groups;
        self.view.counts = counts;
    }
}

/// A length as a count, saturating rather than wrapping.
fn count_of(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// Whether a task still wants drawing: a dropped task is history, not work.
fn live(task: &TaskDto) -> bool {
    task.status != TaskStatusDto::Dropped
}

/// One task as a row.
fn row_of(task: &TaskDto) -> TaskRow {
    let status = task.derived.status;
    TaskRow {
        id: task.id.clone(),
        title: task.title.clone(),
        status,
        word: word(status),
        glyph: glyph(status),
        tone: tone(task),
        line: cut(&second_line(task), LINE_MAX),
        for_you: task.derived.for_you,
        progress: task.last_status.as_ref().and_then(|status| status.progress),
        deps: task.deps.clone(),
        phase: task.phase.clone(),
        lifecycle: task.status,
        scope: task.scope.clone(),
        acceptance: task.acceptance.clone(),
    }
}

/// The word a person reads for a status (`tokens.js` `STATUS`).
pub fn word(status: DerivedStatusDto) -> &'static str {
    match status {
        DerivedStatusDto::ToDo => "To do",
        DerivedStatusDto::Scheduled => "Scheduled",
        DerivedStatusDto::Queued => "Queued",
        DerivedStatusDto::Working => "Working",
        DerivedStatusDto::NeedsYou => "Needs you",
        DerivedStatusDto::Ready => "Ready",
        DerivedStatusDto::Merging => "Merging",
        DerivedStatusDto::Done => "Done",
        DerivedStatusDto::Unknown => "Newer status",
    }
}

/// The one cell a terminal draws for a status, in the mods' order.
pub fn glyph(status: DerivedStatusDto) -> char {
    match status {
        DerivedStatusDto::ToDo => '○',
        DerivedStatusDto::Scheduled => '▤',
        DerivedStatusDto::Queued => '◷',
        DerivedStatusDto::Working => '◐',
        DerivedStatusDto::NeedsYou => '●',
        DerivedStatusDto::Ready => '✓',
        DerivedStatusDto::Merging => '↻',
        DerivedStatusDto::Done => '✔',
        DerivedStatusDto::Unknown => '?',
    }
}

/// The tone a task's row is drawn in (`tokens.js` `statusColor`).
fn tone(task: &TaskDto) -> Tone {
    let derived = &task.derived;
    if task.status == TaskStatusDto::Failed {
        return Tone::Failed;
    }
    if derived.status == DerivedStatusDto::NeedsYou
        && matches!(
            derived.need,
            Some(NeedKindDto::Stopped | NeedKindDto::Provider)
        )
    {
        return Tone::Failed;
    }
    match derived.status {
        DerivedStatusDto::Working => Tone::Blue,
        DerivedStatusDto::NeedsYou => Tone::Waiting,
        DerivedStatusDto::Ready | DerivedStatusDto::Merging | DerivedStatusDto::Done => Tone::Green,
        DerivedStatusDto::ToDo
        | DerivedStatusDto::Scheduled
        | DerivedStatusDto::Queued
        | DerivedStatusDto::Unknown => Tone::Dim,
    }
}

/// The word a task waiting on nothing in particular says (`tokens.js` `NEED`).
pub fn need_word(need: NeedKindDto) -> &'static str {
    match need {
        NeedKindDto::Attention => "Only you can settle this",
        NeedKindDto::Asks => "Asks you something",
        NeedKindDto::Reply => "Waits for your reply",
        NeedKindDto::Stopped => "Agent stopped",
        NeedKindDto::Provider => "Its provider cut it off",
        NeedKindDto::Unknown => "Needs you (newer service)",
    }
}

/// A task's second line: what it says now (`board.js` `secondLine`).
///
/// The order is Shepherdr's: a done task says it is done, then the card's own
/// reason, then why it needs the person, then what a handed-in task waits on,
/// then the agent's last progress line, then the title. A row that says nothing
/// at all is not drawn, so this always answers something.
pub fn second_line(task: &TaskDto) -> String {
    let derived = &task.derived;
    if derived.status == DerivedStatusDto::Done {
        return done_line(task);
    }
    if let Some(reason) = &derived.reason {
        return reason.clone();
    }
    if let Some(need) = derived.need {
        return need_word(need).to_owned();
    }
    if let Some(handed) = handed_in_line(task) {
        return handed.to_owned();
    }
    if let Some(line) = &task.last_status {
        // The engine's own "Waiting: <why>" line keeps the room it was written
        // with, so the path and the task id in it are not cut.
        let max = if line.message.starts_with("Waiting: ") {
            WAITING_MAX
        } else {
            LINE_MAX
        };
        return cut(&line.message, max);
    }
    task.title.clone()
}

/// The second line of a done task: its report's summary, else "Done".
fn done_line(task: &TaskDto) -> String {
    let summary = task
        .attempts
        .iter()
        .filter_map(|attempt| attempt.report.as_ref())
        .map(|report| collapse(&report.summary))
        .rfind(|summary| !summary.is_empty());
    match summary {
        Some(summary) => cut(&summary, LINE_MAX),
        None => "Done".to_owned(),
    }
}

/// What a task that handed its work in is waiting on: its review, its gates.
fn handed_in_line(task: &TaskDto) -> Option<&'static str> {
    match task.status {
        TaskStatusDto::Passed => Some("Reviewed"),
        TaskStatusDto::Reported => {
            let latest = task.attempts.last()?;
            let reviewed = latest.gates.iter().any(|gate| gate.gate == "review");
            Some(if !latest.reviews.is_empty() && !reviewed {
                "In review"
            } else {
                "Running its gates"
            })
        }
        _ => None,
    }
}

/// `text` with every run of whitespace made one space, trimmed.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Cuts `text` to `max` characters, ending in an ellipsis when it was cut.
///
/// It counts characters, not bytes, so a cut never splits a glyph.
pub fn cut(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    if max == 0 {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        let mut cut = head.chars().take(max.saturating_sub(1)).collect::<String>();
        cut.push('…');
        cut
    } else {
        head
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A fixture snapshot, as `GET /api/state` sends one.
    fn board() -> SnapshotDto {
        serde_json::from_str(include_str!("../tests/fixtures/board.json"))
            .expect("the fixture reads")
    }

    fn at(ms: u64) -> u64 {
        ms
    }

    #[test]
    fn the_fold_groups_live_tasks_in_the_mods_order() {
        let mut model = ViewModel::new();
        model.snapshot(board(), at(1_000));
        let view = model.view();
        assert!(view.link.is_live());
        assert_eq!(view.seq, 25);
        let order: Vec<DerivedStatusDto> = view.groups.iter().map(|g| g.status).collect();
        assert_eq!(
            order,
            vec![
                DerivedStatusDto::NeedsYou,
                DerivedStatusDto::Ready,
                DerivedStatusDto::Working,
                DerivedStatusDto::ToDo,
                DerivedStatusDto::Done,
            ]
        );
        // A dropped task is history: it is on no row and in no count.
        assert_eq!(view.counts.total, 6);
        assert!(
            view.groups
                .iter()
                .all(|g| g.tasks.iter().all(|t| t.id != "T7"))
        );
    }

    #[test]
    fn the_newest_task_is_on_top_of_its_group() {
        let mut model = ViewModel::new();
        model.snapshot(board(), at(1_000));
        let done = model
            .view()
            .groups
            .iter()
            .find(|group| group.status == DerivedStatusDto::Done)
            .expect("a done group");
        assert_eq!(
            done.tasks
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            vec!["T6", "T4"]
        );
    }

    #[test]
    fn a_row_reads_its_word_reason_and_progress_from_the_service() {
        let mut model = ViewModel::new();
        model.snapshot(board(), at(1_000));
        let row = |id: &str| {
            model
                .view()
                .groups
                .iter()
                .flat_map(|group| group.tasks.iter())
                .find(|task| task.id == id)
                .unwrap_or_else(|| panic!("{id} is on the board"))
                .clone()
        };
        let working = row("T1");
        assert_eq!(working.word, "Working");
        assert_eq!(working.glyph, '◐');
        assert_eq!(working.tone, Tone::Blue);
        assert_eq!(working.progress, Some(62));
        assert_eq!(working.line, "the rows draw; the counts next");

        let needs = row("T3");
        assert_eq!(needs.word, "Needs you");
        assert_eq!(needs.tone, Tone::Failed, "its attempt failed");
        assert_eq!(needs.line, "the count badge overflows its row at ten");
        assert!(needs.for_you);

        let ready = row("T2");
        assert_eq!(ready.tone, Tone::Green);
        assert!(ready.line.starts_with("Reviewed") || ready.line.contains("tabs"));
    }

    #[test]
    fn a_done_row_says_what_its_report_said() {
        let mut model = ViewModel::new();
        model.snapshot(board(), at(1_000));
        let done = model
            .view()
            .groups
            .iter()
            .filter(|group| group.status == DerivedStatusDto::Done)
            .flat_map(|group| group.tasks.iter())
            .map(|task| (task.id.clone(), task.line.clone()))
            .collect::<Vec<_>>();
        assert!(done.contains(&(
            "T4".to_owned(),
            "toasts: one per news item, deduped by s…".to_owned()
        )));
        assert!(done.contains(&("T6".to_owned(), "Done".to_owned())));
    }

    #[test]
    fn the_counts_are_the_mods_and_the_integration_pr_counts_as_the_persons() {
        let mut model = ViewModel::new();
        let mut snapshot = board();
        snapshot.integration_pr = Some(IntegrationPrDto {
            base: "main".to_owned(),
            branch: "integration/m12".to_owned(),
            landed: 3,
            url: None,
            head: None,
            summary: Default::default(),
        });
        model.snapshot(snapshot, at(1_000));
        let counts = model.view().counts;
        assert_eq!(counts.needs, 2, "T3, plus the pull request");
        assert_eq!(counts.ready, 1);
        assert_eq!(counts.working, 1, "T1");
        assert_eq!(counts.done, 2);
        assert_eq!(counts.total, 6);
        assert_eq!(counts.open_asks, 1);
    }

    #[test]
    fn a_notice_past_the_board_asks_for_a_refetch_and_one_behind_does_not() {
        let mut model = ViewModel::new();
        model.snapshot(board(), at(1_000));
        let notice = |seq: u64| ChangeDto {
            seq,
            events: vec![],
        };
        assert_eq!(model.change(notice(25), at(1_500)), Effect::None);
        assert_eq!(model.change(notice(26), at(1_500)), Effect::Refetch);
        assert_eq!(model.view().feed_seq, 26);
    }

    #[test]
    fn the_hello_moves_the_watermark_without_claiming_a_board() {
        let mut model = ViewModel::new();
        model.hello(40, at(1_000));
        assert_eq!(model.view().feed_seq, 40);
        assert!(model.view().snapshot_at_ms.is_none());
        // No snapshot has been folded, so a notice past the watermark still
        // asks for the board: there is none to be current with.
        let effect = model.change(
            ChangeDto {
                seq: 41,
                events: vec![],
            },
            at(1_100),
        );
        assert_eq!(effect, Effect::Refetch);
    }

    #[test]
    fn a_service_that_never_answers_reads_as_away_with_its_reason() {
        let mut model = ViewModel::new();
        assert_eq!(
            model.view().link.notice(at(1)),
            Some("connecting to the service…".to_owned())
        );
        model.away("no shprd service is running", at(2_000));
        let notice = model.view().link.notice(at(7_000)).expect("a banner");
        assert!(notice.starts_with("service away"), "{notice}");
        assert!(notice.contains("no shprd service is running"), "{notice}");
        assert!(notice.contains("(5s)"), "{notice}");
    }

    #[test]
    fn a_board_that_goes_quiet_reads_as_stale_and_a_snapshot_brings_it_back() {
        let mut model = ViewModel::new();
        model.snapshot(board(), at(1_000));
        model.tick(at(1_000 + STALE_AFTER_MS - 1));
        assert!(model.view().link.is_live(), "not stale yet");
        model.tick(at(1_000 + STALE_AFTER_MS));
        match &model.view().link {
            Link::Away { reason, .. } => assert!(reason.contains("has not answered"), "{reason}"),
            other => panic!("expected away, got {other:?}"),
        }
        // The worker's reconnect refetches, which is what clears the banner.
        model.snapshot(board(), at(1_000 + STALE_AFTER_MS + 500));
        assert!(model.view().link.is_live());
    }

    #[test]
    fn a_ping_keeps_a_quiet_board_live() {
        let mut model = ViewModel::new();
        model.snapshot(board(), at(1_000));
        for step in 1..=6 {
            let now = 1_000 + step * (STALE_AFTER_MS / 3);
            model.heard(now);
            model.tick(now);
            assert!(model.view().link.is_live(), "ping {step}");
        }
    }

    #[test]
    fn a_second_line_says_what_a_person_needs_to_read() {
        let snapshot = board();
        let task = |id: &str| {
            snapshot
                .tasks
                .iter()
                .find(|task| task.id == id)
                .expect("the fixture has it")
                .clone()
        };
        // A reason wins over the agent's progress line.
        assert_eq!(
            second_line(&task("T3")),
            "the count badge overflows its row at ten"
        );
        // A need with no reason says what it waits for.
        let mut waiting = task("T1");
        waiting.derived = shprd_api::dto::TaskDerivedDto {
            status: DerivedStatusDto::NeedsYou,
            need: Some(NeedKindDto::Asks),
            reason: None,
            for_you: false,
        };
        assert_eq!(second_line(&waiting), "Asks you something");
        // A handed-in task says what is left.
        let mut handed = task("T1");
        handed.status = TaskStatusDto::Passed;
        handed.derived = shprd_api::dto::TaskDerivedDto {
            status: DerivedStatusDto::Ready,
            need: None,
            reason: None,
            for_you: true,
        };
        assert_eq!(second_line(&handed), "Reviewed");
        // A task with nothing said yet falls back to its title.
        let mut bare = task("T1");
        bare.derived = shprd_api::dto::TaskDerivedDto {
            status: DerivedStatusDto::ToDo,
            need: None,
            reason: None,
            for_you: false,
        };
        bare.last_status = None;
        assert_eq!(second_line(&bare), bare.title);
    }

    #[test]
    fn a_cut_counts_characters_and_ends_in_an_ellipsis() {
        assert_eq!(cut("  short  ", LINE_MAX), "short");
        assert_eq!(cut("abcdef", 6), "abcdef");
        assert_eq!(cut("abcdefg", 6), "abcde…");
        assert_eq!(cut("ab", 0), "");
        assert_eq!(cut("●●●●", 3), "●●…");
    }

    #[test]
    fn every_word_has_a_glyph_and_a_spelling() {
        for status in ORDER {
            assert!(!glyph(status).is_ascii() || glyph(status) == '○');
            assert!(!word(status).is_empty());
        }
    }
}
