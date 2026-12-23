//! The `watch` verb: poll every working agent and apply the dry/hand-off state
//! machine to what its pane and its transcript say.
//!
//! A working agent the host calls idle is watched as closely as one that is
//! quiet: past the machine's idle ceiling, and with no report or gate result
//! since it stopped, the attempt is escalated with "idle, no report". A pane
//! parked at its own prompt is the one stall the silence rule can never see.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use shprd_agents::spec::TranscriptFormat;
use shprd_agents::transcript::cwd_slug;
use shprd_core::config::MergePolicy;
use shprd_core::event::{Actor, Event, EventKind, Finding, ReportStatus, Severity};
use shprd_core::gate::{REVIEW_GATE, findings_repeat};
use shprd_core::log::{Clock, SystemClock};
use shprd_core::state::{RunState, Task, TaskStatus};
use shprd_mux::{AgentState, Host, MuxError, PaneId};
use shprd_views::news::NewsEvent;
use shprd_watch::machine::{Action, EXIT_REASON, Health, Inputs, ParkReason, Policy, Watch};
use shprd_watch::records::RecordError;
use shprd_watch::records::claude::scan_claude;
use shprd_watch::records::pi::scan_pi;
use shprd_watch::records::sqlite::{scan_kilo, scan_opencode};
use shprd_watch::screen::{Sampler, ScreenSignal, sample};

use crate::cli::WatchArgs;
use crate::cmd::handoff::{HandoffRequest, handoff};
use crate::cmd::spawn::{self, Program, SpawnEnv};
use crate::cmd::{deliver, review, verdict};
use crate::ctx::{CliError, Ctx};

/// Whether process `pid` is still running.
fn process_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(true)
}

/// How long a permission card must be open before its pane may call it stale.
///
/// A prompt takes a moment to draw after the hook raises its card; reading the
/// pane inside that window would close a card whose prompt is about to appear.
const PROMPT_DRAW_GRACE_MS: u64 = 15_000;

/// How many lines of a pane a prompt check reads.
///
/// A prompt is taller than the twenty lines a stale card used to look at: a
/// dialog with several choices, or one that wraps, moved "(y/n)" out of the
/// tail and its card was answered "deny" under a live prompt.
const PROMPT_SCREEN_LINES: usize = 120;

/// Screen text that means a permission prompt is waiting for a keypress.
///
/// The match is on the whole screen, never on the agent's own output: a line a
/// worker printed with "(y/n)" in it is not a prompt, and a prompt that has
/// moved up the screen still is. Only the lines below the last prompt-like
/// marker count, so the answer already typed above a still-open dialog is not
/// read as the dialog being gone.
const PERMISSION_PROMPT_MARKERS: [&str; 6] = [
    "do you want to",
    "esc to cancel",
    "(y/n)",
    "don't ask again",
    "allow this",
    "waiting for your input",
];

/// How many non-blank lines may follow the last prompt marker for a prompt to
/// still be waiting.
///
/// A live dialog ends at or just under its last marker ("esc to cancel", the
/// choices, a footer). An answered prompt has the agent's own output below it,
/// which is far longer.
const PROMPT_TAIL_LINES: usize = 8;

/// Whether `screen` shows a permission prompt that is still waiting.
///
/// Only the lines below the last prompt-like marker count: a marker with a
/// screenful of output under it is an answered prompt left in the scrollback,
/// and a card must not stay open for it.
fn screen_shows_prompt(screen: &str) -> bool {
    let screen = screen.to_lowercase();
    let lines: Vec<&str> = screen.lines().collect();
    let Some(last) = lines.iter().rposition(|line| {
        PERMISSION_PROMPT_MARKERS
            .iter()
            .any(|marker| line.contains(marker))
    }) else {
        return false;
    };
    lines[last + 1..]
        .iter()
        .filter(|line| !line.trim().is_empty())
        .count()
        <= PROMPT_TAIL_LINES
}

/// Whether the pane of `task` is readable and shows no permission prompt.
///
/// `false` whenever the answer is uncertain: no pane, a host that will not
/// hand the screen over, or a host that reports the agent blocked.
fn prompt_is_gone(mux: &dyn Host, env: &SpawnEnv<'_>, task: &Task) -> bool {
    let Some(attempt) = task.attempts.last() else {
        return false;
    };
    let Some(tab) = recorded_tab(env, &task.id, attempt.n) else {
        return false;
    };
    let Ok(Some(pane)) = pane_for(mux, env, &tab) else {
        return false;
    };
    if matches!(mux.agent_state(&pane), Ok(AgentState::Blocked)) {
        return false;
    }
    let Ok(screen) = mux.read(&pane, PROMPT_SCREEN_LINES) else {
        return false;
    };
    !screen_shows_prompt(&screen)
}

/// Closes every open permission card whose prompt is gone.
///
/// A prompt answered in the pane, declined by the program's own timeout or left
/// behind by an agent that moved on leaves nobody to read the card's answer,
/// yet its hook may sit blocked for the rest of the card's life. The prompt is
/// gone when the hook that raised the card has exited, or when the worker's
/// pane no longer shows one, for a card with no owner only (after a short draw
/// grace). The card is closed with the reason "prompt gone", never a choice, and
/// leaves For you. A card whose owner is alive, one with no owner and no readable
/// pane, or one already answered, is left alone.
pub(crate) fn close_stale_asks(
    mux: &dyn Host,
    env: &SpawnEnv<'_>,
    state: &RunState,
    now_ms: u64,
    lines: &mut Vec<String>,
) {
    let queue = shprd_core::ask::AskQueue::for_repo(&env.ctx.root);
    let engine = env.ctx.as_actor(Actor::Engine);
    for ((task, ask), record) in state.asks.iter() {
        if let Some(answer) = &record.answer {
            // The log closed it (a landing, a drop, a retry) or a person
            // answered it, but the queue file has no answer: `ask list` and a
            // waiting hook read the queue, so the card would stay open there
            // for ever. The queue is brought in step with the log.
            if matches!(queue.answer_of(task, ask), Ok(None))
                && queue.read(task, ask).is_ok()
                && queue.close(task, ask, &answer.text, now_ms).is_ok()
            {
                lines.push(format!("closed the card {ask} of {task} in the queue"));
            }
            continue;
        }
        if record.expires_at_ms.is_some_and(|until| until <= now_ms) {
            continue;
        }
        if matches!(queue.answer_of(task, ask), Ok(Some(_))) {
            continue;
        }
        // A question is the agent asking the person for something only they
        // know. Its hook may be gone (the worker's tab exited), but the card
        // is the person's: it stays open so their answer is recorded and the
        // next attempt's brief carries it. It closes when it expires, or when
        // its task lands or is dropped.
        // The one exception: the person answered it in the worker's own
        // terminal (or the coordinator relayed an answer there) and the
        // worker carried on. The worker's record holds that answer, so the
        // card closes with it instead of staying a stale Needs you.
        if record.kind == shprd_core::ask::AskKind::Question {
            let Some(answer) = state
                .tasks
                .get(task)
                .and_then(|task| terminal_answer(env, task, &record.text, record.created_at_ms))
            else {
                continue;
            };
            close_with_answer(&queue, &engine, task, ask, answer, now_ms, lines);
            continue;
        }
        // A card with an owner closes only when that process has gone: a live
        // hook may still read its answer, whatever the pane shows. The pane
        // speaks only for a permission card nobody owns.
        let gone = match queue.owner_of(task, ask) {
            Some(pid) => !process_alive(pid),
            None => {
                record.kind == shprd_core::ask::AskKind::Permission
                    && now_ms.saturating_sub(record.created_at_ms) >= PROMPT_DRAW_GRACE_MS
                    && state
                        .tasks
                        .get(task)
                        .is_some_and(|task| prompt_is_gone(mux, env, task))
            }
        };
        if !gone {
            continue;
        }
        // The card closes with its own reason, never a refusal or choice nobody
        // made; nothing is committed when the queue write fails.
        let answer = shprd_core::state::CLOSED_PROMPT_GONE.to_string();
        close_with_answer(&queue, &engine, task, ask, answer, now_ms, lines);
    }
}

/// The most of the end of a worker's record read for an answer.
const RECORD_TAIL_BYTES: u64 = 64 * 1024 * 1024;

/// What the person answered to the question `text` in the worker's own
/// terminal, read from its Claude Code record, or `None` when the record shows
/// no answer (or no record is readable).
fn terminal_answer(
    env: &SpawnEnv<'_>,
    task: &Task,
    text: &str,
    raised_at_ms: u64,
) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let attempt = task.attempts.last()?;
    let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, Path::new(&attempt.worktree));
    let dir = env
        .transcript_roots
        .claude_dir()
        .join("projects")
        .join(slug);
    let mut file = std::fs::File::open(newest_jsonl(&dir)?).ok()?;
    // A record not written since the card was raised holds no answer to it.
    let written = file.metadata().ok()?.modified().ok()?;
    let written_ms = written
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|since| since.as_millis() as u64)?;
    if written_ms < raised_at_ms {
        return None;
    }
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(RECORD_TAIL_BYTES)))
        .ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    shprd_agents::transcript::claude_answered_question(&bytes, text, raised_at_ms)
}

/// Closes one card in the queue and the log with `answer`, as the engine.
///
/// Nothing is committed when the queue write fails.
fn close_with_answer(
    queue: &shprd_core::ask::AskQueue,
    engine: &Ctx,
    task: &str,
    ask: &str,
    answer: String,
    now_ms: u64,
    lines: &mut Vec<String>,
) {
    if let Err(err) = queue.close(task, ask, &answer, now_ms) {
        eprintln!("warning: could not close the card {ask} of {task}: {err}");
        return;
    }
    let closed_by_pane = answer == shprd_core::state::CLOSED_PROMPT_GONE;
    match engine.commit(EventKind::AskAnswered {
        task: task.to_string(),
        ask: ask.to_string(),
        answer,
    }) {
        Ok(_) if closed_by_pane => lines.push(format!(
            "closed the card {ask} of {task}: its prompt is gone"
        )),
        Ok(_) => lines.push(format!(
            "closed the card {ask} of {task}: answered in the worker's terminal"
        )),
        Err(err) => eprintln!("warning: could not close the card {ask} of {task}: {err}"),
    }
}

/// The newest `*.jsonl` file in `dir`, if the directory holds one.
///
/// A directory that cannot be read yields `None`: a missing record says
/// nothing about the agent's health.
fn newest_jsonl(dir: &Path) -> Option<PathBuf> {
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
        let later = match &newest {
            Some((seen, _)) => modified >= *seen,
            None => true,
        };
        if later {
            newest = Some((modified, path));
        }
    }
    newest.map(|(_, path)| path)
}

/// The newest record `claude` wrote for `worktree`.
///
/// Its project directory is the program's own fold of the worktree path, taken
/// from the one function the chat reads with
/// ([`shprd_agents::transcript::cwd_slug`]): a watchdog and a chat must never
/// disagree about which folder a program put a session in, and the fold turns
/// `_`, `.` and every other non-alphanumeric character into `-`.
fn claude_record(home: &Path, worktree: &Path) -> Option<PathBuf> {
    let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, worktree);
    newest_jsonl(&home.join(".claude").join("projects").join(slug))
}

/// The newest record `pi` wrote for `worktree`.
///
/// Its session directory is the program's own fold of the worktree path, from
/// the same [`shprd_agents::transcript::cwd_slug`] the chat uses: the path
/// without its leading `/`, separated by `-`, wrapped in `--`.
fn pi_record(home: &Path, worktree: &Path) -> Option<PathBuf> {
    let slug = cwd_slug(TranscriptFormat::PiJsonl, worktree);
    let dir = home.join(".pi").join("agent").join("sessions");
    newest_jsonl(&dir.join(slug))
}

/// The newest provider error `program` recorded for `worktree` at or after
/// `since_ms`.
///
/// A record that cannot be read is not an error here: a missing or
/// half-written transcript is not evidence that the agent is dry, and codex
/// keeps no record we can classify, so both answer `None`.
/// What a worker's own record says: the cut it ends on, if any, and its
/// newest activity.
///
/// The cut is [`shprd_watch::records::locate::cut_since`] from when the current
/// worker started (`started_ms`), so a cut the previous session in the same
/// worktree ended on is not read as this worker's. The activity is the scan's
/// newest timestamp since the attempt began (`since_ms`), kept only when it is
/// not ahead of `now_ms`.
fn record_facts(
    program: &Program,
    roots: &shprd_agents::transcript::Roots,
    worktree: &Path,
    (since_ms, started_ms): (u64, u64),
    now_ms: u64,
) -> (Option<RecordError>, Option<u64>) {
    let cut = shprd_watch::records::locate::cut_since(
        &program.spec.id,
        &roots.home,
        worktree,
        Some(started_ms),
    )
    .map(|cut| RecordError {
        kind: cut.kind,
        message: cut.message,
        at_ms: Some(cut.at_ms),
        resets_at_ms: cut.resets_at_ms,
    });
    let activity = record_scan(program, roots, worktree, since_ms)
        .and_then(|scan| scan.last_activity_ms)
        .filter(|at| *at <= now_ms);
    (cut, activity)
}

/// The scan of a worker's record since `since_ms`, for its activity.
fn record_scan(
    program: &Program,
    roots: &shprd_agents::transcript::Roots,
    worktree: &Path,
    since_ms: u64,
) -> Option<shprd_watch::records::Scan> {
    let home = roots.home.as_path();
    let scan = match program.spec.id.as_str() {
        "claude" => scan_claude(&claude_record(home, worktree)?, since_ms),
        "pi" => scan_pi(&pi_record(home, worktree)?, since_ms),
        "opencode" => scan_opencode(
            &roots.data_home.join("opencode").join("opencode.db"),
            worktree,
            since_ms,
        ),
        "kilo" => scan_kilo(
            &roots.data_home.join("kilo").join("kilo.db"),
            worktree,
            since_ms,
        ),
        _ => return None,
    };
    scan.ok()
}

/// The reason an [`EventKind::Available`] event carries.
///
/// A canary that spends quota is not wired yet: the watchdog re-admits a dry
/// agent when its cooldown elapses, and nothing probed the agent at all. The
/// record says so rather than claiming a reset the provider never gave, so a
/// reader of the log is not told about a check that never happened.
const CANARY_REASON: &str = "cooldown elapsed, unprobed";

/// The reason an [`EventKind::Available`] event carries when the program's
/// own quota probe said it has capacity again.
const CANARY_PROBED_REASON: &str = "quota probe says it has capacity again";

/// What a due canary found out about a dry program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CanaryWord {
    /// Re-admit it, for the reason given.
    Recovered(&'static str),
    /// Its quota probe still says it is spent: keep it dry for another backoff.
    Spent,
}

/// The canary a watcher asks: the program's quota probe, for the programs that
/// have one (`claude`, `codex`, `kilo`). `None` is a program no probe answers
/// for, which is re-admitted when its cooldown ends, as before.
pub type CanaryProbe = fn(&str, &Path, u64) -> Option<shprd_agents::quota::QuotaState>;

/// The real canary: one quota probe, which reads the program's own usage
/// endpoint and spends nothing.
fn quota_canary(agent: &str, home: &Path, now_ms: u64) -> Option<shprd_agents::quota::QuotaState> {
    let program = shprd_watch::fallback::program_of(agent);
    if !matches!(program, "claude" | "codex" | "kilo") {
        return None;
    }
    let mut ctx = shprd_agents::quota::ProbeContext::new(home.to_path_buf());
    ctx.now_ms = now_ms;
    Some(shprd_agents::quota::probe(program, &ctx).state)
}

/// The canary of a program no probe answers for: its cooldown is the word.
fn no_canary(_: &str, _: &Path, _: u64) -> Option<shprd_agents::quota::QuotaState> {
    None
}

/// How many due canaries in a row may find a program's quota probe unable to
/// answer (no credentials, a bad response, no network) before the cooldown alone
/// is taken as the word: each is one more backoff kept dry instead of a
/// re-admission nobody checked (A29).
const MAX_UNANSWERED: u32 = 2;

/// What the cooldown-only re-admission says after the probe could not answer.
const CANARY_UNANSWERED_REASON: &str = "cooldown elapsed, its quota probe could not answer";

/// Per agent, the due canaries in a row whose probe could not answer.
fn unanswered_counts() -> &'static std::sync::Mutex<BTreeMap<String, u32>> {
    static COUNTS: std::sync::OnceLock<std::sync::Mutex<BTreeMap<String, u32>>> =
        std::sync::OnceLock::new();
    COUNTS.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()))
}

/// What a canary's answer means for a dry program.
///
/// A program with no probe (`pi`, `opencode`: neither has a usage endpoint to
/// ask) is re-admitted by its cooldown, and the record says it was unprobed. A
/// program whose probe exists but could not answer is held for up to
/// [`MAX_UNANSWERED`] more backoffs first.
fn canary_word(agent: &str, answer: Option<shprd_agents::quota::QuotaState>) -> CanaryWord {
    use shprd_agents::quota::QuotaState;
    let mut counts = match unanswered_counts().lock() {
        Ok(counts) => counts,
        Err(poisoned) => poisoned.into_inner(),
    };
    match answer {
        Some(QuotaState::Ok) => {
            counts.remove(agent);
            CanaryWord::Recovered(CANARY_PROBED_REASON)
        }
        Some(QuotaState::Dry) => {
            counts.remove(agent);
            CanaryWord::Spent
        }
        Some(QuotaState::Unknown) => {
            let seen = counts.entry(agent.to_string()).or_insert(0);
            *seen += 1;
            if *seen <= MAX_UNANSWERED {
                CanaryWord::Spent
            } else {
                counts.remove(agent);
                CanaryWord::Recovered(CANARY_UNANSWERED_REASON)
            }
        }
        // No probe at all: the cooldown is the word.
        None => CanaryWord::Recovered(CANARY_REASON),
    }
}

/// How long the orchestrator may sit on a prompt of its own before the
/// watchdog says so.
///
/// Answering it is the human's job, not the watchdog's, so the wait is short:
/// a notice nobody can deliver is news the human needs while the tab waits.
const ORCHESTRATOR_BLOCKED_AFTER_MS: u64 = 120_000;

/// What the watchdog says when the orchestrator will not take a notice.
const ORCHESTRATOR_WAITING: &str = "the orchestrator is waiting on its own prompt";

/// Every working attempt's watchdog, one pane each.
pub struct Watcher {
    /// Per attempt: the state machine's memory and the screen sampler.
    watches: BTreeMap<(String, u32, String), (Watch, Sampler)>,
    /// Per agent that went dry: the memory its attempt left behind.
    ///
    /// An attempt's watch is dropped when it is handed off, but the outgoing
    /// agent's dry mark outlives the attempt: without this map nothing would
    /// ever clear it, and the roster would skip that agent for good.
    cooldowns: BTreeMap<String, Watch>,
    /// The thresholds and backoffs the state machine runs under.
    policy: Policy,
    /// Per rejected `findings.json`: the mtime already escalated.
    ///
    /// A reviewer's bad file is one escalation, not one per tick: the mark is
    /// cleared by a rewrite, which is the reviewer's second chance.
    rejected: BTreeMap<PathBuf, SystemTime>,
    /// Per review request: the mtime of the unreadable `findings.json` the
    /// reviewer was asked to rewrite.
    ///
    /// The reviewer is asked once. A file rewritten and still unreadable, or one
    /// left untouched past [`shprd_core::review::REWRITE_GRACE`], is escalated.
    rewrite_asked: BTreeMap<(PathBuf, u64), SystemTime>,
    /// Per reviewer tab: the last lines its pane showed.
    ///
    /// A pane that is gone cannot be read, so the output a crash card quotes is
    /// the last sample taken while the reviewer was alive.
    reviewer_tails: BTreeMap<String, String>,
    /// When a review request was first seen with no reviewer tab recorded.
    untabbed_since: BTreeMap<(String, u32, u64), std::time::Instant>,
    /// When each reviewer tab was first missing from the host without this
    /// watcher ever having seen it alive. Cleared when the tab shows up.
    unseen_since: BTreeMap<String, std::time::Instant>,
    /// How long a tab never seen alive may stay missing before it is a crash.
    unseen_grace: std::time::Duration,
    /// When the orchestrator was first seen waiting on a prompt of its own.
    ///
    /// `None` while it is not, so the clock starts the first tick that finds
    /// it blocked and stops when the human has answered.
    orchestrator_blocked_since: Option<u64>,
    /// Whether the current wait has already been escalated.
    ///
    /// A human who leaves the prompt for an hour has one thing to read, not
    /// one line per tick.
    orchestrator_escalated: bool,
    /// The probe a due canary asks (the quota probe; a test injects its own).
    canary: CanaryProbe,
}

impl Watcher {
    /// A watcher with no memory yet, running under `policy`.
    pub fn new(policy: Policy) -> Self {
        Self {
            watches: BTreeMap::new(),
            cooldowns: BTreeMap::new(),
            policy,
            rejected: BTreeMap::new(),
            rewrite_asked: BTreeMap::new(),
            reviewer_tails: BTreeMap::new(),
            untabbed_since: BTreeMap::new(),
            unseen_since: BTreeMap::new(),
            unseen_grace: shprd_core::review::REWRITE_GRACE,
            orchestrator_blocked_since: None,
            orchestrator_escalated: false,
            // A test never asks a real usage endpoint; one that needs a canary
            // sets its own with `with_canary`.
            canary: if cfg!(test) { no_canary } else { quota_canary },
        }
    }

    /// This watcher with `grace` as the time a never-seen reviewer tab may be
    /// missing before it is called a crash.
    #[cfg(test)]
    fn with_unseen_grace(mut self, grace: std::time::Duration) -> Self {
        self.unseen_grace = grace;
        self
    }

    /// This watcher with `probe` as its canary, for a test that must not call
    /// a real quota endpoint.
    #[cfg(test)]
    fn with_canary(mut self, probe: CanaryProbe) -> Self {
        self.canary = probe;
        self
    }

    /// Polls every working attempt once at `now_ms`, returning what it did.
    ///
    /// One task going wrong never stops the pass: a failed hand-off is
    /// escalated and the next task is still watched.
    pub fn tick(
        &mut self,
        mux: &dyn Host,
        env: &SpawnEnv<'_>,
        now_ms: u64,
    ) -> Result<Vec<String>, CliError> {
        let (state, events) = env.ctx.load_owned()?;
        let mut lines = Vec::new();
        // One part going wrong is a line, never the end of the pass: every task
        // after it is still watched.
        if let Err(err) = self.tick_cooldowns(env, &state, now_ms, &mut lines) {
            lines.push(format!("warning: the cooldown check failed: {err}"));
        }
        self.tick_reviews(mux, env, &state, true, &mut lines);
        close_stale_asks(mux, env, &state, now_ms, &mut lines);
        for task in state.tasks.values() {
            // Only work in flight is watched: a task that reported has nothing
            // to hand over, and one a human dropped is nobody's worker to miss.
            if task.status != TaskStatus::Working {
                continue;
            }
            if let Err(err) = tick_task(self, mux, env, (&state, &events), task, now_ms, &mut lines)
            {
                lines.push(format!("warning: could not watch {}: {err}", task.id));
            }
        }
        let working = |task: &String, n: &u32, agent: &String| {
            state
                .tasks
                .get(task)
                .and_then(|task| task.attempts.last())
                .is_some_and(|last| last.n == *n && &last.agent == agent)
        };
        self.watches
            .retain(|key, _| working(&key.0, &key.1, &key.2));
        // Last, and from the state this pass left behind: a verdict it just
        // recorded is the freshest thing the orchestrator needs to hear.
        if let Err(err) = self.notify(mux, env, now_ms, &mut lines) {
            lines.push(format!("warning: the orchestrator notice failed: {err}"));
        }
        Ok(lines)
    }

    /// The part of the watchdog the service's own pass runs: the cards whose
    /// prompt is gone, and the reviewers that ended without a verdict.
    ///
    /// The service does not run [`Watcher::tick`] (its drive guard refuses a
    /// second driver), so without this the stale-card closer, the reviewer
    /// rewrite request and the "reviewer never started" card would never run in
    /// a service-driven run. Verdicts are not decided here: the pass's own
    /// review step records them. One failing task never stops the rest.
    pub fn sweep(&mut self, mux: &dyn Host, env: &SpawnEnv<'_>, now_ms: u64) -> Vec<String> {
        let mut lines = Vec::new();
        let state = match env.ctx.load() {
            Ok((state, _)) => state,
            Err(err) => return vec![format!("warning: the sweep could not read the log: {err}")],
        };
        self.tick_reviews(mux, env, &state, false, &mut lines);
        close_stale_asks(mux, env, &state, now_ms, &mut lines);
        lines
    }

    /// Records the verdict of every review that has finished writing.
    ///
    /// The reviewer runs outside the repository, so it cannot record anything
    /// itself: it writes `findings.json` and stops, and this pass is what turns
    /// that file into the gate result the run waits for.
    fn tick_reviews(
        &mut self,
        mux: &dyn Host,
        env: &SpawnEnv<'_>,
        state: &RunState,
        decide: bool,
        lines: &mut Vec<String>,
    ) {
        let Some(reviews) = reviews_dir(env) else {
            return;
        };
        // A verdict is the engine's to record, whoever started the watch: the
        // reviewer writes findings and nothing else, so the actor that folds
        // them into a gate result is always the engine.
        let engine = env.ctx.as_actor(Actor::Engine);
        for task in state.tasks.values() {
            let Some(attempt) = awaiting_review(task) else {
                continue;
            };
            let path = review::findings_path(&reviews, &env.run, &task.id, attempt);
            let requested_at = task
                .latest_attempt()
                .and_then(|found| found.reviews.last())
                .map_or(0, |request| request.at_ms);
            let Some(modified) = shprd_core::review::settled_since(&path, requested_at) else {
                // No findings file at all: the reviewer is still working, or it
                // ended without writing any. A file older than the request is
                // another review's or a plant, so it is no verdict either. A
                // file that exists but is not settled is mid-write, and is
                // never a crash.
                if (!path.exists() || settled_mtime(&path).is_some())
                    && let Err(err) =
                        self.watch_reviewer(mux, env, state, (&task.id, attempt), lines)
                {
                    lines.push(format!(
                        "warning: could not watch {}'s reviewer: {err}",
                        task.id
                    ));
                }
                continue;
            };
            if let Err(err) = verdict::read_findings(&path) {
                // One bad file is one escalation, whichever pass noticed it: the
                // body begins with the marker the service's own pass compares, so
                // `watch` and `serve` cannot each escalate the same file.
                let marker = shprd_core::review::invalid_findings_prefix(&task.id);
                if shprd_core::tick::invalid_findings_escalated(state, task) {
                    continue;
                }
                if self.rejected.get(&path) == Some(&modified) {
                    continue;
                }
                // The reviewer gets one chance to fix its own file before a
                // person is told: it is still open and knows what it wrote.
                let request = task
                    .latest_attempt()
                    .and_then(|found| found.reviews.last())
                    .map_or(0, |request| request.seq);
                let key = (path.clone(), request);
                match self.rewrite_asked.get(&key) {
                    None => {
                        if ask_rewrite(mux, env, (&task.id, attempt), &err.to_string()) {
                            self.rewrite_asked.insert(key, modified);
                            lines.push(format!(
                                "asked {}'s reviewer to rewrite findings.json",
                                task.id
                            ));
                            continue;
                        }
                    }
                    Some(asked) => {
                        let waited = modified
                            .elapsed()
                            .is_ok_and(|age| age >= shprd_core::review::REWRITE_GRACE);
                        if *asked == modified && !waited {
                            continue;
                        }
                    }
                }
                self.rejected.insert(path, modified);
                match env.ctx.commit(EventKind::Escalated {
                    task: Some(task.id.clone()),
                    body: format!("{marker}{err}"),
                    default_action: String::from(shprd_core::review::INVALID_FINDINGS_ACTION),
                }) {
                    Ok(_) => lines.push(format!("escalated {}: invalid findings.json", task.id)),
                    Err(err) => lines.push(format!(
                        "warning: could not escalate {}'s findings.json: {err}",
                        task.id
                    )),
                }
                continue;
            }
            if !decide {
                continue;
            }
            // One review that cannot be decided is that task's trouble: say so
            // and carry on with the others.
            let outcome =
                match verdict::submit_verdict(mux, &engine, home_of(env), &task.id, attempt) {
                    Ok(outcome) => outcome,
                    Err(err) => {
                        lines.push(format!(
                            "{}: its review could not be decided: {err}",
                            task.id
                        ));
                        continue;
                    }
                };
            let word = match outcome {
                verdict::Outcome::Passed => "passed",
                verdict::Outcome::SentBack { .. } | verdict::Outcome::Escalated { .. } => "failed",
                // The service's own pass decided it while this one was reading
                // the packet: one review, one verdict, and nothing to say.
                verdict::Outcome::AlreadyDecided => continue,
            };
            lines.push(format!("\u{25c7} {} review {word}", task.id));
        }
    }

    /// Samples a reviewer that has not written findings yet, and raises a card
    /// when its tab is gone: it exited or was killed without a verdict.
    ///
    /// One card per reviewer tab, whichever pass or restart noticed it; a
    /// retried review opens a new tab and is watched afresh. A host that cannot
    /// answer says nothing about the reviewer, so it is never read as an exit.
    fn watch_reviewer(
        &mut self,
        mux: &dyn Host,
        env: &SpawnEnv<'_>,
        state: &RunState,
        (task, attempt): (&str, u32),
        lines: &mut Vec<String>,
    ) -> Result<(), CliError> {
        let record = review::tab_record_path(&env.briefs_dir, &env.run, task, attempt);
        let Some(tab) = std::fs::read_to_string(record)
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|tab| !tab.is_empty())
        else {
            // A request with no tab record and no findings: the start failed
            // half-way or the service died between the launch and the record.
            // Give a start in flight the rewrite grace, then call it a crashed
            // reviewer so a person (or `review --again`) can recover it.
            let request = state
                .tasks
                .get(task)
                .and_then(|found| found.latest_attempt())
                .and_then(|found| found.reviews.last())
                .map_or(0, |request| request.seq);
            let since = *self
                .untabbed_since
                .entry((task.to_string(), attempt, request))
                .or_insert_with(std::time::Instant::now);
            let marker = verdict::reviewer_crash_marker(task, attempt, "none");
            if since.elapsed() >= shprd_core::review::REWRITE_GRACE
                && !state
                    .escalations
                    .iter()
                    .any(|card| card.body.starts_with(&marker) && card.seq > request)
            {
                verdict::record_reviewer_crash(
                    env.ctx,
                    task,
                    attempt,
                    "none",
                    "no reviewer tab was recorded for this review request",
                )?;
                lines.push(format!("escalated {task}: its reviewer never started"));
            }
            return Ok(());
        };
        let marker = verdict::reviewer_crash_marker(task, attempt, &tab);
        if state
            .escalations
            .iter()
            .any(|card| card.body.starts_with(&marker))
        {
            return Ok(());
        }
        match pane_for(mux, env, &tab) {
            Ok(Some(pane)) => {
                self.unseen_since.remove(&tab);
                if let Ok(screen) = mux.read(&pane, 20) {
                    self.reviewer_tails.insert(tab, screen);
                }
            }
            Ok(None) | Err(MuxError::NotFound { .. }) => {
                // A tab this watcher saw alive and then lost is a reviewer that
                // ended. One it never saw may be a slow start the host has not
                // listed yet (a pi reviewer takes a while to show up), so it is
                // given the grace before it is called a crash.
                if !self.reviewer_tails.contains_key(&tab) {
                    let since = *self
                        .unseen_since
                        .entry(tab.clone())
                        .or_insert_with(std::time::Instant::now);
                    if since.elapsed() < self.unseen_grace {
                        return Ok(());
                    }
                }
                self.unseen_since.remove(&tab);
                let tail = self.reviewer_tails.remove(&tab).unwrap_or_default();
                verdict::record_reviewer_crash(env.ctx, task, attempt, &tab, &tail)?;
                lines.push(format!(
                    "escalated {task}: the reviewer ended without findings"
                ));
            }
            Err(err) => eprintln!("warning: cannot look up the reviewer tab of {task}: {err}"),
        }
        Ok(())
    }

    /// Polls the agents a hand-off left behind, so their cooldown still ends.
    ///
    /// A watch that emitted [`Action::HandOff`] moves here when its attempt is
    /// over: the outgoing agent is still marked dry in the log, and only a
    /// probe that is due can clear that mark. An entry the log no longer calls
    /// dry is dropped, because there is nothing left to clear.
    fn tick_cooldowns(
        &mut self,
        env: &SpawnEnv<'_>,
        state: &RunState,
        now_ms: u64,
        lines: &mut Vec<String>,
    ) -> Result<(), CliError> {
        let policy = self.policy.clone();
        let idle = Inputs {
            now_ms,
            record_error: None,
            serve: None,
            screen: None,
            process_exited: false,
            record_activity_ms: None,
            report_or_gate_ms: None,
        };
        let mut finished: Vec<String> = Vec::new();
        for (agent, watch) in self.cooldowns.iter_mut() {
            if !state.agents.get(agent).is_some_and(|info| info.dry) {
                finished.push(agent.clone());
                continue;
            }
            let probe_due = watch
                .step(&idle, &policy)
                .iter()
                .any(|action| matches!(action, Action::Canary));
            if !probe_due {
                continue;
            }
            // The program's quota probe is asked (A29). A program it cannot
            // answer for is re-admitted because the cooldown is over, and the
            // recorded reason says exactly that.
            let reason = match canary_word(
                agent,
                (self.canary)(agent, &env.transcript_roots.home, now_ms),
            ) {
                CanaryWord::Recovered(reason) => reason,
                CanaryWord::Spent => {
                    watch.canary_result(false, now_ms, &policy);
                    continue;
                }
            };
            let follow = watch.canary_result(true, now_ms, &policy);
            if !follow
                .iter()
                .any(|action| matches!(action, Action::MarkAvailable))
            {
                continue;
            }
            // The watchdog is the engine, whatever actor started it: a
            // re-admission is the engine's, and only the engine or a human
            // may record one.
            env.ctx
                .as_actor(Actor::Engine)
                .commit(EventKind::Available {
                    agent: agent.clone(),
                    reason: String::from(reason),
                })?;
            lines.push(format!("available again: {agent}"));
            finished.push(agent.clone());
        }
        for agent in finished {
            self.cooldowns.remove(&agent);
        }
        Ok(())
    }

    /// Wakes the orchestrator with whatever needs it to act.
    ///
    /// An interactive CLI agent only acts when it is given input, so a run
    /// whose workers report and whose reviews decide still sits idle unless
    /// something types at it. This pass is that something: one prompt, in the
    /// orchestrator's pane, and one event recording how far it has been told.
    ///
    /// Nothing here fails the tick. A run with no orchestrator pane recorded,
    /// or a prompt the host refuses, prints the notices in the watchdog's own
    /// output instead, and leaves the watermark where it was so no news is
    /// lost: the next pass says it again. A run with no coordinator at all is
    /// the service-driven default rather than a fault, so nothing is printed at
    /// a person who is not there to read it; the watermark stays where it was,
    /// so a coordinator added later hears the news. A pane showing a prompt of
    /// its own
    /// is not typed at at all: its next line would be read as the answer to
    /// that prompt, not as a notice.
    fn notify(
        &mut self,
        mux: &dyn Host,
        env: &SpawnEnv<'_>,
        now_ms: u64,
        lines: &mut Vec<String>,
    ) -> Result<(), CliError> {
        let (state, events) = env.ctx.load_owned()?;
        let tasks = env.settings.resolve(None).tasks();
        let allowances: BTreeMap<String, u32> = state
            .tasks
            .values()
            .map(|task| {
                (
                    task.id.clone(),
                    shprd_core::gate::allowance(&state, task, tasks.review_rounds),
                )
            })
            .collect();
        let run = Run {
            merge: tasks.merge,
            review_rounds: tasks.review_rounds,
            allowances: &allowances,
            must_fix: tasks.must_fix,
            now_ms,
        };
        let wanted = notices(&events, state.notified_up_to_seq, run);
        if wanted.is_empty() {
            self.orchestrator_blocked_since = None;
            self.orchestrator_escalated = false;
            return Ok(());
        }
        // Marked as shprd's own: the coordinator's record keeps it a news
        // line, neither the person's bubble nor a turn that clears a standing
        // provider cut.
        let text = shprd_watch::records::from_shprd(&prompt_text(&wanted));
        let delivered = match state.orchestrator.as_ref() {
            Some(info) => {
                let pane = PaneId::new(info.pane.clone());
                if self.awaiting_human(mux, env, &pane, now_ms, lines)? {
                    return Ok(());
                }
                match mux.write(&pane, &text, true) {
                    Ok(()) => Ok(()),
                    Err(err) => Err(err.to_string()),
                }
            }
            None => Err(String::from("no orchestrator pane is recorded")),
        };
        match delivered {
            Ok(()) => {
                // The watermark is committed only after the prompt landed:
                // delivery is what it records, so a lost prompt is retried
                // rather than silently dropped.
                env.ctx
                    .as_actor(Actor::Engine)
                    .commit(EventKind::OrchestratorNotified {
                        up_to_seq: state.last_seq,
                    })?;
                lines.push(format!("woke the orchestrator: {}", wanted[0].line));
                lines.extend(wanted[1..].iter().map(|notice| notice.line.clone()));
            }
            Err(reason) => {
                if state.orchestrator.is_none() {
                    // The default run setup records no coordinator, so there is
                    // nobody to tell and nothing wrong: the tick is what advances
                    // the work, and the watermark stays put so a coordinator
                    // added later still hears the news. Printing it at a person
                    // who did not ask for one is the noise this avoids.
                    return Ok(());
                }
                lines.push(format!("could not tell the orchestrator ({reason}):"));
                lines.extend(wanted.iter().map(|notice| notice.line.clone()));
            }
        }
        Ok(())
    }

    /// True when the orchestrator's pane is waiting on a prompt of its own.
    ///
    /// Typing into that pane answers its prompt instead of waking it, which
    /// can approve or deny something nobody meant to answer, so nothing is
    /// typed and the watermark stays where it was: the notice is retried once
    /// the human has answered. A human who leaves it waiting gets one line and
    /// one escalation, not one of each per tick.
    fn awaiting_human(
        &mut self,
        mux: &dyn Host,
        env: &SpawnEnv<'_>,
        pane: &PaneId,
        now_ms: u64,
        lines: &mut Vec<String>,
    ) -> Result<bool, CliError> {
        if !blocked_on_a_prompt(mux, env, pane) {
            self.orchestrator_blocked_since = None;
            self.orchestrator_escalated = false;
            return Ok(false);
        }
        let since = *self.orchestrator_blocked_since.get_or_insert(now_ms);
        let waited = now_ms.saturating_sub(since);
        if self.orchestrator_escalated || waited < ORCHESTRATOR_BLOCKED_AFTER_MS {
            return Ok(true);
        }
        self.orchestrator_escalated = true;
        let body = format!("{ORCHESTRATOR_WAITING}: answer it in its tab");
        // The watchdog is the engine, whatever actor started it: a run-wide
        // escalation is the engine's to record.
        env.ctx
            .as_actor(Actor::Engine)
            .commit(EventKind::Escalated {
                task: None,
                body: body.clone(),
                default_action: String::from("answer the prompt in the orchestrator's tab"),
            })?;
        lines.push(body);
        Ok(true)
    }
}

/// Whether the orchestrator's pane is waiting on a prompt only a human answers.
///
/// The host's own state is the first signal. A host that cannot report one
/// still shows the CLI's prompt on screen, so the same spec patterns `launch`
/// matches before typing a brief at a fresh agent are asked here too. The
/// watcher does not record which harness the orchestrator runs, so every
/// installed spec's prompts are asked.
///
/// Only a matched pattern blocks. A readable screen showing no prompt is a
/// working orchestrator, and a screen the host will not hand over is no signal
/// at all: both deliver, the way an unknown state does. Counting either as
/// blocked would leave a healthy orchestrator unnoticed until the escalation.
fn blocked_on_a_prompt(mux: &dyn Host, env: &SpawnEnv<'_>, pane: &PaneId) -> bool {
    if matches!(mux.agent_state(pane), Ok(AgentState::Blocked)) {
        return true;
    }
    env.programs.iter().any(|program| {
        deliver::blocking_prompt(mux, pane, &program.spec.blocking_prompts).is_some()
    })
}

/// One thing the orchestrator has to act on, and the event that says so.
#[derive(Debug)]
struct Notice {
    /// The line the orchestrator reads.
    line: String,
}

/// The task an event is about, or `None` for a run-wide one.
fn task_of(kind: &EventKind) -> Option<&str> {
    match kind {
        EventKind::TaskAdded { task, .. }
        | EventKind::Spawned { task, .. }
        | EventKind::Reported { task, .. }
        | EventKind::GatePassed { task, .. }
        | EventKind::GateFailed { task, .. }
        | EventKind::Integrated { task, .. }
        | EventKind::ReviewRequested { task, .. }
        | EventKind::HandedOff { task, .. } => Some(task),
        EventKind::Escalated {
            task: Some(task), ..
        } => Some(task),
        _ => None,
    }
}

/// A notice body the orchestrator can read in one glance.
fn shorten(body: &str) -> String {
    /// How much of an escalation a notice carries.
    const MOST: usize = 120;
    let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if body.chars().count() <= MOST {
        return body;
    }
    let head: String = body.chars().take(MOST).collect();
    format!("{head}\u{2026}")
}

/// How long a completed hand-in may sit with no review requested before the
/// review counts as not started. The tick requests the review within a pass or
/// two, so a shorter silence is the ordinary gap, not news.
const REVIEW_START_GRACE_MS: u64 = 2 * 60_000;

/// What the watch knows about the run when it decides which news to send.
#[derive(Debug, Clone, Copy)]
struct Run<'a> {
    /// The run's merge policy, which the passed-review line states so the
    /// notice and the tick agree about who lands the task.
    merge: MergePolicy,
    /// The review rounds a task may spend (`tasks.review_rounds`); 0 is review off.
    review_rounds: u32,
    /// The allowance of a task a coordinator granted rounds to
    /// (`gate::allowance`); a task not listed has the configured rounds.
    allowances: &'a BTreeMap<String, u32>,
    /// The least severe finding a review must fix (`tasks.must_fix`): only such
    /// findings count when the same one comes back.
    must_fix: Severity,
    /// The wall clock, for how long a hand-in has waited on its review.
    now_ms: u64,
}

/// Why `task`'s review has stalled, when the failure the log ends on is one the
/// coordinator has to look at: the same blocking finding came back in two
/// rounds in a row (said with the rounds left), or the failed rounds reached
/// the task's allowance (`tasks.review_rounds` plus granted rounds; `no round is left`). The planner decides the same way
/// (`shprd_core::gate::after_failure`) and words its card the same way.
fn review_stall(events: &[Event], task: &str, run: Run<'_>) -> Option<String> {
    // The allowance, as the planner counts it: configured plus granted rounds.
    let allowed = run
        .allowances
        .get(task)
        .copied()
        .unwrap_or(run.review_rounds);
    // The newest failed review of each attempt, in attempt order.
    let mut rounds: Vec<(u32, &[Finding])> = Vec::new();
    for event in events {
        if let EventKind::GateFailed {
            task: of,
            attempt,
            gate,
            findings,
            ..
        } = &event.kind
            && of == task
            && gate == REVIEW_GATE
        {
            rounds.retain(|(n, _)| n != attempt);
            rounds.push((*attempt, findings));
        }
    }
    rounds.sort_by_key(|(n, _)| *n);
    if let [.., (before_n, before), (newest_n, newest)] = rounds.as_slice()
        && *newest_n == before_n.saturating_add(1)
        && findings_repeat(before, newest, run.must_fix)
    {
        let failed = u32::try_from(rounds.len()).unwrap_or(u32::MAX);
        return Some(shprd_core::gate::stall_reason(failed, allowed));
    }
    let failed = u32::try_from(rounds.len()).unwrap_or(u32::MAX);
    (failed >= allowed).then(|| shprd_core::gate::stall_reason(failed, allowed))
}

/// The newest failed review's blocking findings of `task`, one phrase.
fn last_findings(events: &[Event], task: &str) -> String {
    let titles: Vec<String> = events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::GateFailed {
                task: of,
                gate,
                findings,
                ..
            } if of == task && gate == REVIEW_GATE => Some(
                findings
                    .iter()
                    .take(4)
                    .map(|finding| finding.title.trim().to_string())
                    .filter(|title| !title.is_empty())
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default();
    if titles.is_empty() {
        String::from("the reviewer wrote no finding")
    } else {
        titles.join("; ")
    }
}

/// Whether a review was requested for this exact attempt of `task`: a request
/// for an earlier attempt is no sign this hand-in's review started.
fn review_requested_for(events: &[Event], task: &str, attempt: u32) -> bool {
    events.iter().any(|event| {
        matches!(
            &event.kind,
            EventKind::ReviewRequested { task: of, attempt: at, .. }
                if of == task && *at == attempt
        )
    })
}

/// The line that turns `event` into an action for `task`, if it needs one.
///
/// Which news wakes the coordinator is decided in one place,
/// [`NewsEvent::reaches_coordinator`]: this only names the kind each log event
/// is and asks that list. A passed review under `ask`, an escalation, a
/// hand-in whose review has not started after a grace, and a failed review
/// whose rounds are spent are "needs you"; every other hand-in or failed review
/// is routine (the tick starts the review, or sends the task back).
fn action_line(
    task: &str,
    event: &Event,
    events: &[Event],
    run: Run<'_>,
    asked: &str,
) -> Option<String> {
    let kind = &event.kind;
    let news = match kind {
        EventKind::GatePassed { gate, .. }
            if gate == REVIEW_GATE && run.merge == MergePolicy::Ask =>
        {
            NewsEvent::NeedsYou
        }
        EventKind::Escalated { .. } => NewsEvent::NeedsYou,
        EventKind::Reported {
            status: ReportStatus::Completed,
            attempt,
            ..
        } if run.review_rounds > 0
            && run.now_ms.saturating_sub(event.at_ms) >= REVIEW_START_GRACE_MS
            && !review_requested_for(events, task, *attempt) =>
        {
            NewsEvent::NeedsYou
        }
        EventKind::Reported {
            status: ReportStatus::Completed,
            ..
        } => NewsEvent::HandedIn,
        EventKind::GateFailed { gate, .. } if gate == REVIEW_GATE => {
            if review_stall(events, task, run).is_some() {
                NewsEvent::NeedsYou
            } else {
                NewsEvent::ReviewFailed
            }
        }
        _ => return None,
    };
    if !news.reaches_coordinator() {
        return None;
    }
    match kind {
        EventKind::GatePassed { .. } => Some(format!(
            "[{task}] review passed: it is ready to land, and its merge policy is ask: \
             tell the person to Review and Accept it in the Tasks pane (they never type \
             a command){asked}"
        )),
        EventKind::Reported { .. } => Some(format!(
            "[{task}] handed in, but its review has not started: ask the human whether to \
             retry the review or take it as it is (the tick has not requested one){asked}"
        )),
        EventKind::GateFailed { attempt, .. } => {
            let why = review_stall(events, task, run).unwrap_or_default();
            Some(stall_line(
                task,
                *attempt,
                &why,
                &last_findings(events, task),
                asked,
            ))
        }
        // A stalled review's card is the coordinator's to settle, like the
        // failed review that raised it; every other escalation is the person's.
        EventKind::Escalated { body, .. }
            if shprd_core::gate::card_attempt(task, body).is_some()
                && body.starts_with(&format!("{task}: its review of ")) =>
        {
            let attempt = shprd_core::gate::card_attempt(task, body).unwrap_or_default();
            let why = review_stall(events, task, run).unwrap_or_else(|| shorten(body));
            Some(stall_line(
                task,
                attempt,
                &why,
                &last_findings(events, task),
                asked,
            ))
        }
        EventKind::Escalated {
            body,
            default_action,
            ..
        } => Some(format!(
            "[{task}] ask the human: {} (default: {default_action})",
            shorten(body)
        )),
        _ => None,
    }
}

/// The notice for a stalled review: why it stalled, the findings, and only the
/// choices that work on a task whose review failed.
///
/// The task is Failed, so `agent handoff` and `agent review` refuse it, and
/// taking it as it is is the person's Accept anyway, never an agent's answer.
/// What works is the card's `retry with another round` (the tick sends the task
/// back, and the new worker can then be prompted) or proposing the drop.
fn stall_line(task: &str, attempt: u32, why: &str, found: &str, asked: &str) -> String {
    let ask = shprd_core::gate::rounds_spent_ask(attempt);
    format!(
        "[{task}] review stalled ({why}); findings: {found}. This is yours, not the \
         person's: settle it yourself. Choices: send it back for one more round (answer its \
         `{ask}` card with `{}`; once the new attempt runs, `shprd agent prompt --task {task}` \
         the worker what to do differently), or propose dropping it with `shprd agent propose \
         drop {task} --reason \"<why>\"`. Then tell the person in one line only what you \
         chose{asked}",
        shprd_core::gate::RETRY_CHOICE
    )
}

/// What the log says this task's worker asked the person, and what they answered.
///
/// It rides on the lines about a hand-in so a coordinator never has to guess whether a
/// worker asked (a false "it never asked you" came from a notice that did not say).
/// Empty when the worker raised no ask.
fn ask_history(events: &[Event], task: &str) -> String {
    let mut asks: Vec<(String, String, Option<String>)> = Vec::new();
    for event in events {
        match &event.kind {
            EventKind::AskRaised {
                task: of,
                ask,
                text,
                ..
            } if of == task => asks.push((ask.to_string(), shorten(text), None)),
            EventKind::AskAnswered {
                task: of,
                ask,
                answer,
                ..
            } if of == task => {
                if let Some(found) = asks
                    .iter_mut()
                    .find(|(id, _, _)| id.as_str() == ask.as_str())
                {
                    found.2 = Some(shorten(answer));
                }
            }
            _ => {}
        }
    }
    if asks.is_empty() {
        return String::new();
    }
    let said: Vec<String> = asks
        .iter()
        .map(|(_, text, answer)| match answer {
            Some(answer) => {
                format!("the worker asked the person \"{text}\" and they answered \"{answer}\"")
            }
            None => format!("the worker asked the person \"{text}\" and it is not answered yet"),
        })
        .collect();
    format!(
        " [from the log: {}; never say it did not ask]",
        said.join("; ")
    )
}

/// What the orchestrator has not been told yet and has to act on.
///
/// The answer is the *current* state of each task, read off the newest event
/// about it, never the log's history: a log that holds thousands of old
/// escalations still yields one line per task at most. `since` is the last
/// sequence the orchestrator was told about, so a restart replays nothing.
/// `run` carries the merge policy (the passed-review line states it so the notice
/// and the tick agree about who lands the task), the review rounds and the clock.
fn notices(events: &[Event], since: Option<u64>, run: Run<'_>) -> Vec<Notice> {
    let older = |seq: u64| since.is_some_and(|since| seq <= since);
    let mut plan: Vec<String> = Vec::new();
    let mut newest: BTreeMap<String, &Event> = BTreeMap::new();
    let mut previous: BTreeMap<String, &Event> = BTreeMap::new();
    let mut last_run_wide: Option<&Event> = None;
    for event in events {
        if let EventKind::TaskAdded { task, .. } = &event.kind
            && !plan.contains(task)
        {
            plan.push(task.clone());
        }
        if let Some(task) = task_of(&event.kind) {
            if let Some(was) = newest.insert(task.to_string(), event) {
                previous.insert(task.to_string(), was);
            }
        } else if matches!(event.kind, EventKind::Escalated { .. }) {
            last_run_wide = Some(event);
        }
    }

    let mut wanted = Vec::new();
    for task in &plan {
        let Some(event) = newest.get(task) else {
            continue;
        };
        if older(event.seq) {
            continue;
        }
        // Don't nag: an identical escalation body for a task that was already
        // delivered is the same news, and nothing else has happened since.
        let repeats = match (&event.kind, previous.get(task).copied()) {
            (
                EventKind::Escalated { body, .. },
                Some(Event {
                    seq,
                    kind: EventKind::Escalated { body: was, .. },
                    ..
                }),
            ) => was == body && older(*seq),
            _ => false,
        };
        if repeats {
            continue;
        }
        if let Some(line) = action_line(task, event, events, run, &ask_history(events, task)) {
            wanted.push(Notice { line });
        }
    }

    if let Some(event) = last_run_wide
        && !older(event.seq)
        && let EventKind::Escalated {
            body,
            default_action,
            ..
        } = &event.kind
    {
        wanted.push(Notice {
            line: format!(
                "[run] ask the human: {} (default: {default_action})",
                shorten(body)
            ),
        });
    }

    // Every task integrated is the run's cue to gate and land. Only the last
    // integration is the news; a finished run is nobody's cue.
    let finished = events
        .iter()
        .any(|event| matches!(event.kind, EventKind::RunFinished { .. }));
    let integrated = plan.iter().all(|task| {
        newest
            .get(task)
            .is_some_and(|event| matches!(event.kind, EventKind::Integrated { .. }))
    });
    if !finished
        && integrated
        && let Some(seq) = plan
            .iter()
            .filter_map(|task| newest.get(task).map(|event| event.seq))
            .max()
        && !older(seq)
    {
        wanted.push(Notice {
            line: String::from("all tasks integrated: shprd gate, then shprd land"),
        });
    }
    wanted
}

/// The one prompt that carries `wanted`.
fn prompt_text(wanted: &[Notice]) -> String {
    let count = match wanted.len() {
        1 => String::from("1 thing needs you"),
        n => format!("{n} things need you"),
    };
    let mut text = format!("shprd: {count}\n");
    text.push_str(
        &wanted
            .iter()
            .map(|notice| notice.line.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    );
    text
}

/// One pass over one working task: read its pane and record, then act.
fn tick_task(
    watcher: &mut Watcher,
    mux: &dyn Host,
    env: &SpawnEnv<'_>,
    run: (&RunState, &[Event]),
    task: &Task,
    now_ms: u64,
    lines: &mut Vec<String>,
) -> Result<(), CliError> {
    let (state, events) = run;
    let Some(attempt) = task.attempts.last() else {
        return Ok(());
    };
    let agent = attempt.agent.clone();
    let Some(tab) = recorded_tab(env, &task.id, attempt.n) else {
        return Ok(());
    };
    let Ok(program) = spawn::program_of(&env.programs, &agent) else {
        return Ok(());
    };

    let pane = match pane_for(mux, env, &tab) {
        Ok(pane) => pane,
        Err(MuxError::NotFound { .. }) => None,
        // A host that cannot answer says nothing about the agent: skipping the
        // tick keeps the watch, because a transient error is not an exit.
        Err(err) => {
            eprintln!("warning: cannot look up the tab of {}: {err}", task.id);
            return Ok(());
        }
    };
    let key = (task.id.clone(), attempt.n, agent.clone());
    // What the log already knows outlives any one watchdog: a restart must not
    // hand off a worker that already died its budget's worth of times, nor
    // escalate an attempt a human has already been asked about.
    let streak = exit_streak(events, &task.id);
    let parked = parked(events, &task.id);
    let (watch, sampler) = watcher
        .watches
        .entry(key.clone())
        .or_insert_with(|| (Watch::new(), Sampler::new()));
    watch.resume(streak, parked);
    let (screen, process_exited) = observe(
        mux,
        pane.as_ref(),
        &program.spec.dry_patterns,
        sampler,
        now_ms,
    );
    let since_ms = spawned_at_ms(events, &task.id, attempt.n);
    // A pane that is not there yet is not a worker that died: a hand-off starts
    // a new process, and reading the gap as an exit would spend the whole exit
    // budget before the newcomer had a chance to run. A start the log places
    // after `now_ms` means the two clocks disagree, which proves nothing
    // either, so only a start this tick can measure counts.
    let started_at = worker_started_at_ms(events, &task.id, attempt.n);
    let starting_up = started_at <= now_ms && now_ms.saturating_sub(started_at) < EXIT_GRACE_MS;
    // The first worker of an attempt that ends inside the start window never
    // started: it is a failed attempt the person restarts, not a worker to hand
    // on silently, and the board must not go on saying it is working.
    if starting_up
        && first_worker(events, &task.id, attempt.n)
        && let Some(why) = ended_at_start(mux, pane.as_ref())
    {
        env.ctx.commit(EventKind::Reported {
            task: task.id.clone(),
            attempt: attempt.n,
            status: ReportStatus::Failed,
            summary: format!("the worker ended within seconds of starting ({why})"),
            tests: Vec::new(),
            checks: Vec::new(),
            changed_paths: Vec::new(),
            commit: None,
            skills_used: Vec::new(),
            proofs: Vec::new(),
        })?;
        lines.push(format!("worker of {} ended at start: {why}", task.id));
        watcher.watches.remove(&key);
        return Ok(());
    }
    let process_exited = process_exited && !starting_up;
    // A worker that handed in `completed` and then ended is finished, not dead:
    // its exit is the normal one, so nothing is handed off and no stop is told.
    if process_exited && handed_in_completed(events, &task.id, attempt.n) {
        let asked = shprd_asked_to_quit(events, &task.id, attempt.n);
        let message = finished_exit_message(mux, pane.as_ref(), asked);
        // Recorded once: the next tick finds the line and stays quiet.
        if !exit_recorded_for(events, &task.id) {
            env.ctx.commit(EventKind::TaskStatus {
                task: task.id.clone(),
                message: message.clone(),
                progress: None,
            })?;
            lines.push(format!("worker of {} finished: {message}", task.id));
        }
        watcher.watches.remove(&key);
        return Ok(());
    }
    // A worker whose pane is gone and that never handed in is recorded stopped
    // in this very pass, so its slot frees even if nothing can replace it. The
    // hand-off below restarts it (a stopped attempt may be handed on, worktree
    // and commits kept) and a failed or exhausted one leaves the escalation
    // card the coordinator restarts it from.
    if process_exited {
        stop_lost_attempt(env, events, &task.id, attempt.n, true, lines);
    }
    // The record is read for what it *ends* on (A6): one 429 two minutes into
    // a two-hour attempt that the agent carried on past is not a cut, and a
    // cut an earlier worker's session ended on (the same program handed back
    // to in the same worktree) is not this worker's.
    let (record_error, record_activity_ms) = record_facts(
        program,
        &env.transcript_roots,
        Path::new(&attempt.worktree),
        (since_ms, started_at),
        now_ms,
    );
    let inputs = Inputs {
        now_ms,
        record_error,
        serve: None,
        screen,
        process_exited,
        record_activity_ms,
        report_or_gate_ms: reported_or_gated_ms(events, &task.id, attempt.n, now_ms),
    };
    let mut queue = watch.step(&inputs, &watcher.policy);
    let mut handed_off: Option<(String, bool)> = None;
    let mut canary_reason = CANARY_REASON;
    queue.reverse();
    while let Some(action) = queue.pop() {
        match action {
            Action::MarkDry {
                reason,
                reset_at_ms,
            } => {
                if state.agents.get(&agent).is_some_and(|info| info.dry) {
                    continue;
                }
                env.ctx.commit(EventKind::Dry {
                    agent: agent.clone(),
                    reason: reason.clone(),
                    reset_at_ms,
                })?;
                lines.push(format!("dry {} ({agent}): {reason}", task.id));
            }
            Action::HandOff { reason, dry } => {
                let request = HandoffRequest {
                    task: task.id.clone(),
                    reason,
                    to: None,
                    role: None,
                    // A dry agent needs a different worker; an agent whose
                    // process died is still perfectly able to take its own
                    // task back in a fresh process.
                    same_worker: !dry,
                    opening: None,
                };
                match handoff(mux, env, &request) {
                    Ok(report) => {
                        lines.push(format!("handed off {} to {}", task.id, report.to));
                        handed_off = Some((report.to, dry));
                    }
                    Err(err) => {
                        // One failed hand-off is one escalation, not one a
                        // tick: the same call would fail the same way, so the
                        // escalation this records parks the watch from the next
                        // tick on, and nothing here decides it twice.
                        escalate(env, &task.id, &err, lines);
                        break;
                    }
                }
            }
            Action::Escalate { reason } => {
                env.ctx.commit(EventKind::Escalated {
                    task: Some(task.id.clone()),
                    body: format!("{agent} {reason}"),
                    default_action: String::from("pick the task up by hand"),
                })?;
                lines.push(format!("escalated {}: {reason}", task.id));
            }
            // The program's quota probe is asked; a program no probe answers
            // for is re-admitted because its cooldown is over, and the
            // recorded reason says exactly that.
            Action::Canary => {
                let due = matches!(
                    &watch.health,
                    Health::Dry { retry_at_ms, .. } if now_ms >= *retry_at_ms
                );
                if due {
                    let word = canary_word(
                        &agent,
                        (watcher.canary)(&agent, &env.transcript_roots.home, now_ms),
                    );
                    canary_reason = match word {
                        CanaryWord::Recovered(reason) => reason,
                        CanaryWord::Spent => CANARY_REASON,
                    };
                    let mut follow = watch.canary_result(
                        matches!(word, CanaryWord::Recovered(_)),
                        now_ms,
                        &watcher.policy,
                    );
                    follow.reverse();
                    queue.extend(follow);
                }
            }
            Action::MarkAvailable => {
                env.ctx.commit(EventKind::Available {
                    agent: agent.clone(),
                    reason: String::from(canary_reason),
                })?;
                lines.push(format!("available again: {agent}"));
            }
        }
    }
    // The attempt is over, but what the watch knows is not always done with.
    if let Some((to, dry)) = handed_off
        && let Some((mut watch, _)) = watcher.watches.remove(&key)
    {
        if dry {
            // The outgoing agent's cooldown outlives the attempt: its watch
            // moves to the map that clears the dry mark when the probe is due.
            watcher.cooldowns.insert(agent.clone(), watch);
        } else {
            // A lost worker dry nothing, so the attempt simply continues under
            // its new process. The watch follows it, because the count of exits
            // is what turns a crash loop into an escalation.
            watch.after_handoff();
            watcher
                .watches
                .insert((task.id.clone(), attempt.n, to), (watch, Sampler::new()));
        }
    }
    Ok(())
}

/// Whether the attempt ever handed in, with any status.
fn has_reported(events: &[Event], task: &str, attempt: u32) -> bool {
    events.iter().any(|event| {
        matches!(&event.kind, EventKind::Reported { task: id, attempt: n, .. }
            if id == task && *n == attempt)
    })
}

/// Records an attempt whose worker is gone, that nobody could replace and that
/// never reported, as stopped.
///
/// Without it the board keeps the task Working for ever, its slot stays taken
/// and a restart is refused. The escalation the caller already raised is the
/// card the coordinator restarts it from, keeping the worktree and its commits.
/// An attempt that handed in is left alone: the hand-in is the engine's to
/// review. A failed write is a line in the pass, not a failed pass.
fn stop_lost_attempt(
    env: &SpawnEnv<'_>,
    events: &[Event],
    task: &str,
    attempt: u32,
    process_exited: bool,
    lines: &mut Vec<String>,
) {
    if !process_exited || has_reported(events, task, attempt) {
        return;
    }
    match env.ctx.commit(EventKind::TaskStopped {
        task: task.to_string(),
        attempt,
    }) {
        Ok(_) => lines.push(format!(
            "stopped {task}: its worker is gone and no report followed"
        )),
        Err(err) => lines.push(format!("cannot record {task} as stopped: {err}")),
    }
}

/// Records that a hand-off failed, without stopping the pass.
fn escalate(env: &SpawnEnv<'_>, task: &str, err: &CliError, lines: &mut Vec<String>) {
    let kind = EventKind::Escalated {
        task: Some(task.to_string()),
        body: format!(
            "{}: {}",
            ParkReason::HandoffFailed.marker(),
            handoff_failure_detail(task, err)
        ),
        default_action: String::from("stop the run"),
    };
    match env.ctx.commit(kind) {
        Ok(_) => lines.push(format!("escalated {task}: {err}")),
        Err(err) => lines.push(format!("cannot escalate {task}: {err}")),
    }
}

/// How long a worker may still show no pane after it started before the
/// watchdog reads that as its process having exited.
///
/// A hand-off writes its event before the newcomer's tab answers, so without
/// this every hand-off would look like two exits in a row.
const EXIT_GRACE_MS: u64 = 60_000;

/// The tab id an attempt recorded when it spawned, if the record is there.
fn recorded_tab(env: &SpawnEnv<'_>, task: &str, attempt: u32) -> Option<String> {
    let path = spawn::tab_path(&env.briefs_dir, &env.run, task, attempt);
    Some(std::fs::read_to_string(path).ok()?.trim().to_string())
}

/// The home directory the environment's briefs sit under.
///
/// The briefs are keyed on the repository (`<home>/.shprd/briefs/<repo key>`),
/// so the home is not a fixed number of parents up: it is the state
/// directory's parent, which the layout knows.
fn home_of<'a>(env: &'a SpawnEnv<'_>) -> Option<&'a Path> {
    Some(env.home.as_path())
}

/// The directory review packets live under, keyed on the repository as well as
/// the run: `<home>/.shprd/reviews/<repo key>`.
///
/// It is derived from the environment's layout, which already carries the
/// repository key its briefs do, so one service's several repositories never
/// read one another's findings.
fn reviews_dir(env: &SpawnEnv<'_>) -> Option<PathBuf> {
    Some(env.layout.reviews_root())
}

/// The mtime of `path`, when the file is old enough for the watchdog to read.
///
/// A restart asks the same question: findings that are not settled yet may
/// still be being written, so `review --again` must not delete them. The settle
/// window is [`shprd_core::review`]'s, because the service's own pass reads the
/// same file and must trust it at the same age.
pub(crate) fn settled_mtime(path: &Path) -> Option<SystemTime> {
    shprd_core::review::settled_mtime(path)
}

/// Tells a reviewer its `findings.json` could not be read and asks it to write
/// the file again, returning whether the message reached its pane.
fn ask_rewrite(
    mux: &dyn Host,
    env: &SpawnEnv<'_>,
    (task, attempt): (&str, u32),
    err: &str,
) -> bool {
    let record = review::tab_record_path(&env.briefs_dir, &env.run, task, attempt);
    let Some(tab) = std::fs::read_to_string(record)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|tab| !tab.is_empty())
    else {
        return false;
    };
    let Ok(Some(pane)) = pane_for(mux, env, &tab) else {
        return false;
    };
    let text = format!(
        "Your findings.json could not be read ({}). Rewrite it as one valid JSON array of findings, with nothing before or after the array, then stop.",
        err.replace('\n', " ")
    );
    mux.write(&pane, &shprd_watch::records::from_shprd(&text), true)
        .is_ok()
}

/// The attempt of `task` a review is still owed for, if there is one.
///
/// It is [`shprd_core::tick::awaiting_verdict`], because the service's own pass
/// decides a review too: the two must ask the same question of the same state.
fn awaiting_review(task: &Task) -> Option<u32> {
    shprd_core::tick::awaiting_verdict(task)
}

/// The pane `tab` holds, or `None` when the host no longer has it.
///
/// Only a host that answered without the tab says the agent is gone. A host
/// that failed to answer is an error the caller must not read as an exit: a
/// transient failure would otherwise mark a working agent dry and hand its task
/// to somebody else.
pub(crate) fn pane_for(
    mux: &dyn Host,
    env: &SpawnEnv<'_>,
    tab: &str,
) -> Result<Option<PaneId>, MuxError> {
    let name = spawn::repo_space_name(&env.repo_name);
    let Some(space) = mux.find_space(&name)? else {
        // The repository's space is gone, but a tab may still be somewhere and
        // a headless agent never had one: everything is asked before the agent
        // is called gone.
        return Ok(every_tab(mux)?
            .into_iter()
            .find(|listed| listed.id.as_str() == tab)
            .map(|listed| listed.root_pane));
    };
    let mut tabs = mux.list_tabs(&space.id)?;
    if !tabs.iter().any(|listed| listed.id.as_str() == tab) {
        // A headless agent is in no space at all.
        tabs = every_tab(mux)?;
    }
    Ok(tabs
        .iter()
        .find(|listed| listed.id.as_str() == tab)
        .map(|listed| listed.root_pane.clone()))
}

/// Every tab the host has, across every space it can list.
///
/// A host that cannot list spaces contributes nothing rather than failing the
/// pass: a task's tab is then simply not found, which is the answer a host that
/// cannot say gives.
fn every_tab(mux: &dyn Host) -> Result<Vec<shprd_mux::Tab>, MuxError> {
    let mut tabs = Vec::new();
    // A host with headless agents only has no spaces to list; any other error
    // is "could not ask", never "no tabs".
    match mux.list_spaces() {
        Ok(spaces) => {
            for space in spaces {
                tabs.extend(mux.list_tabs(&space.id)?);
            }
        }
        Err(MuxError::Unsupported(_)) => {}
        Err(err) => return Err(err),
    }
    // Headless agents have no tab in any space: the host lists them by label.
    tabs.extend(mux.list_agents()?.into_iter().map(|agent| agent.tab));
    Ok(tabs)
}

/// Reads the pane once, folding a closed pane into "the process exited".
fn observe(
    mux: &dyn Host,
    pane: Option<&PaneId>,
    patterns: &[String],
    sampler: &mut Sampler,
    now_ms: u64,
) -> (Option<ScreenSignal>, bool) {
    let Some(pane) = pane else {
        return (None, true);
    };
    match sample(mux, pane, patterns, sampler, now_ms) {
        Ok(signal) => (Some(signal), false),
        Err(MuxError::NotFound { .. }) => (None, true),
        Err(_) => (None, false),
    }
}

/// When the attempt last reported or recorded a gate result, if it ever did.
///
/// The idle ceiling is about *no news*, so this is the newest thing the attempt
/// itself said. A timestamp the log places after `now_ms` is left out: the two
/// clocks disagree, which proves nothing about when it happened.
fn reported_or_gated_ms(events: &[Event], task: &str, attempt: u32, now_ms: u64) -> Option<u64> {
    events.iter().rev().find_map(|event| {
        let mine = match &event.kind {
            EventKind::Reported {
                task: id,
                attempt: n,
                ..
            }
            | EventKind::GatePassed {
                task: id,
                attempt: n,
                ..
            }
            | EventKind::GateFailed {
                task: id,
                attempt: n,
                ..
            } => id == task && *n == attempt,
            _ => false,
        };
        (mine && event.at_ms <= now_ms).then_some(event.at_ms)
    })
}

/// Whether the attempt has handed in as `completed`: a worker that then ends
/// has finished.
fn handed_in_completed(events: &[Event], task: &str, attempt: u32) -> bool {
    events.iter().any(|event| {
        matches!(
            &event.kind,
            EventKind::Reported { task: id, attempt: n, status: ReportStatus::Completed, .. }
                if id == task && *n == attempt
        )
    })
}

/// The prefix of the status line that records a finished worker's exit.
const FINISHED_EXIT_PREFIX: &str = "worker finished after a completed hand-in";

/// The line recorded when a worker that handed in `completed` has ended: the
/// exit code when the host knows it, and whether shprd asked it to quit.
fn finished_exit_message(mux: &dyn Host, pane: Option<&PaneId>, asked: bool) -> String {
    let code = pane
        .and_then(|pane| mux.exit_of(pane).ok().flatten())
        .and_then(|outcome| outcome.exit_code)
        .map_or_else(
            || String::from("no exit code"),
            |code| format!("exit {code}"),
        );
    format!(
        "{FINISHED_EXIT_PREFIX}; {code}; {}",
        quit_request_note(asked)
    )
}

/// The recorded fact of whether shprd asked the worker to quit.
fn quit_request_note(asked: bool) -> &'static str {
    if asked {
        "shprd asked it to quit"
    } else {
        "shprd did not ask it to quit"
    }
}

/// Whether shprd stopped this attempt's agent itself (the `task.stop` verb,
/// recorded as `TaskStopped`), as opposed to the worker ending on its own.
fn shprd_asked_to_quit(events: &[Event], task: &str, attempt: u32) -> bool {
    events.iter().any(|event| {
        matches!(
            &event.kind,
            EventKind::TaskStopped { task: id, attempt: n } if id == task && *n == attempt
        )
    })
}

/// Whether a finished worker's exit is already on the log for `task`.
fn exit_recorded_for(events: &[Event], task: &str) -> bool {
    events.iter().any(|event| {
        matches!(
            &event.kind,
            EventKind::TaskStatus { task: id, message, .. }
                if id == task && message.starts_with(FINISHED_EXIT_PREFIX)
        )
    })
}

/// Whether the attempt's newest worker is the one its spawn started: no
/// hand-off has replaced it.
fn first_worker(events: &[Event], task: &str, attempt: u32) -> bool {
    events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::Spawned {
                task: id,
                attempt: n,
                ..
            } if id == task => Some(*n == attempt),
            EventKind::HandedOff { task: id, .. } if id == task => Some(false),
            _ => None,
        })
        .unwrap_or(false)
}

/// Why a worker's terminal ended, with its exit code and the last lines on its
/// screen; `None` while it still runs or the host cannot say.
///
/// A pane the host no longer has is an end with nothing left to read.
fn ended_at_start(mux: &dyn Host, pane: Option<&PaneId>) -> Option<String> {
    let Some(pane) = pane else {
        return Some(String::from("its terminal closed; no exit code"));
    };
    let outcome = match mux.exit_of(pane) {
        Ok(Some(outcome)) => outcome,
        Ok(None) => return None,
        Err(MuxError::NotFound { .. }) => {
            return Some(String::from("its terminal closed; no exit code"));
        }
        Err(_) => return None,
    };
    let code = outcome.exit_code.map_or_else(
        || String::from("no exit code"),
        |code| format!("exit {code}"),
    );
    let screen = mux.read(pane, 40).unwrap_or_default();
    let tail: Vec<&str> = screen
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let tail = tail[tail.len().saturating_sub(3)..].join(" | ");
    let tail: String = tail.chars().take(300).collect();
    Some(if tail.is_empty() {
        code
    } else {
        format!("{code}; last lines: {tail}")
    })
}

/// When the attempt's current worker started: its spawn, or the hand-off that
/// replaced it, whichever is newer. Zero when the log says neither, which only
/// errs towards believing the first observation.
fn worker_started_at_ms(events: &[Event], task: &str, attempt: u32) -> u64 {
    events
        .iter()
        .rev()
        .find(|event| match &event.kind {
            EventKind::Spawned {
                task: id,
                attempt: n,
                ..
            } => id == task && *n == attempt,
            // A hand-off does not carry the attempt, but it cannot cross one
            // either: a new attempt starts with a spawn.
            EventKind::HandedOff { task: id, .. } => id == task,
            _ => false,
        })
        .map(|event| event.at_ms)
        .unwrap_or(0)
}

/// The words a failed hand-off is escalated in.
fn handoff_failure_detail(task: &str, err: &CliError) -> String {
    format!("the hand-off of {task} failed: {err}")
}

/// Whether this task's watch is parked, and since when.
///
/// The one rule for the whole question: among the task's events of kind
/// `Spawned`, `HandedOff` and a parking `Escalated`, the latest by `seq` decides
/// it, and the watch is parked iff that latest event is a parking escalation.
/// So every way of lifting a parking is the same event shape - a spawn or a
/// hand-off after the escalation, whether a new attempt, a human handing the
/// task to a fresh worker or a human retrying a failed hand-off - and every
/// other kind of escalation, which is a human's to answer, leaves the parking
/// exactly as it was.
fn parked(events: &[Event], task: &str) -> Option<(u64, ParkReason)> {
    let mut latest: Option<(u64, Option<(u64, ParkReason)>)> = None;
    for event in events {
        let parking = match &event.kind {
            EventKind::Spawned { task: id, .. } | EventKind::HandedOff { task: id, .. }
                if id == task =>
            {
                None
            }
            EventKind::Escalated {
                task: Some(id),
                body,
                ..
            } if id == task => {
                // An escalation about anything but a parking leaves the rule's
                // question unanswered, so it must not count as "the latest".
                let Some(why) = ParkReason::of_body(body) else {
                    continue;
                };
                Some((event.at_ms, why))
            }
            _ => continue,
        };
        if latest.is_none_or(|(seq, _)| event.seq >= seq) {
            latest = Some((event.seq, parking));
        }
    }
    latest.and_then(|(_, parking)| parking)
}

/// How many of this task's workers the log says have already exited in a row.
///
/// The log is the one source of truth for the exit streak: a watchdog that
/// restarts reads the count back instead of starting at zero, so a crash loop
/// still meets the budget it earned. Only a `HandedOff` carrying [`EXIT_REASON`]
/// is an exit, and it adds one. A spawn starts the count over, and so does a
/// hand-off for any other reason - a human handing the task to another worker -
/// because both are a new worker, which has proved nothing yet and must not
/// inherit the budget the last one spent.
fn exit_streak(events: &[Event], task: &str) -> usize {
    let mut streak: usize = 0;
    for event in events {
        match &event.kind {
            EventKind::Spawned { task: id, .. } if id == task => streak = 0,
            EventKind::HandedOff {
                task: id, reason, ..
            } if id == task => {
                streak = if reason.as_deref() == Some(EXIT_REASON) {
                    streak.saturating_add(1)
                } else {
                    0
                };
            }
            _ => {}
        }
    }
    streak
}

/// When the attempt's `spawned` event was written, or zero if the log lost it.
fn spawned_at_ms(events: &[Event], task: &str, attempt: u32) -> u64 {
    events
        .iter()
        .rev()
        .find(|event| match &event.kind {
            EventKind::Spawned {
                task: id,
                attempt: n,
                ..
            } => id == task && *n == attempt,
            _ => false,
        })
        .map(|event| event.at_ms)
        .unwrap_or(0)
}

/// The line a watchdog prints when the run already has one.
const ALREADY_WATCHING: &str = "another watchdog is already running for this run";

/// The file a run's single watchdog holds: `watch.lock` beside the event log,
/// so one run's claim is never another's.
fn lock_path(log_path: &Path) -> PathBuf {
    log_path.with_file_name("watch.lock")
}

/// Claims the run's watchdog slot, holding it until the process exits.
///
/// One watchdog per run is what makes the verdicts and the hand-offs add up,
/// and nothing that starts one can promise it alone: when a host refuses to
/// close both the stale pane and its replacement, two `shprd watch` processes
/// are left in one run. The kernel's lock settles that without one polling the
/// other: the OS drops it when the process dies, so a crashed watchdog never
/// leaves a claim behind, and a duplicate gets `Ok(None)` and steps aside.
///
/// `Ok(None)` is not an error: the duplicate is harmless once it exits.
fn claim_run(log_path: &Path) -> Result<Option<std::fs::File>, CliError> {
    let path = lock_path(log_path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| lock_error(&path, source))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|source| lock_error(&path, source))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(source)) => Err(lock_error(&path, source)),
    }
}

/// The failure a lock file's I/O maps to, naming the file.
fn lock_error(path: &Path, source: std::io::Error) -> CliError {
    CliError::other(anyhow::anyhow!(
        "could not lock {}: {source}",
        path.display()
    ))
}

/// How many passes in a row may fail before the watchdog gives up.
const MAX_CONSECUTIVE_FAILURES: u32 = 10;

/// The `watch` verb: poll every working agent once per interval.
///
/// The loop only ends when the caller stops it: an unattended run wants the
/// watchdog up for as long as the run lasts, and `--once` is how a caller asks
/// for a single pass.
pub fn run_verb(ctx: &Ctx, args: &WatchArgs, home: Option<&Path>) -> Result<(), CliError> {
    crate::cmd::drive_guard::check(ctx, &crate::ctx::resolve_home(home)?, "watch")?;
    // The claim comes first, before the watchdog reads anything: a duplicate
    // must do nothing but step aside, and a second reading of the run's state
    // is already a second watchdog's work.
    let Some(_claim) = claim_run(&ctx.log_path)? else {
        println!("{ALREADY_WATCHING}");
        return Ok(());
    };
    let mux = spawn::real_mux();
    let env = spawn::build_env(ctx, home)?;
    let mut watcher = Watcher::new(Policy::default());
    let mut failures = 0_u32;
    loop {
        let now_ms = SystemClock.now_ms();
        match watcher.tick(&mux, &env, now_ms) {
            Ok(lines) => {
                failures = 0;
                for line in lines {
                    println!("{line}");
                }
            }
            // One transient log or lock error must not end the watchdog for the
            // rest of the run; only a streak of them does.
            Err(err) if !args.once && failures + 1 < MAX_CONSECUTIVE_FAILURES => {
                failures += 1;
                eprintln!("watch: pass failed ({failures}/{MAX_CONSECUTIVE_FAILURES}): {err}");
            }
            Err(err) => return Err(err),
        }
        if args.once {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(args.interval_ms));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::process::Command;

    use shprd_agents::spec::HarnessSpec;
    use shprd_core::config::Skills;
    use shprd_core::event::{Actor, ReportStatus, ResourceAction, ResourceKind};
    use shprd_git::worktree::Layout;
    use shprd_mux::fake::FakeMux;
    use shprd_mux::{AgentState, PaneId};
    use tempfile::TempDir;

    use crate::cmd::spawn::SpawnRequest;
    use crate::cmd::spawn::fault::{Fault, FlakyMux};
    use shprd_watch::machine::IDLE_REPORT_FACTOR;

    use super::*;

    /// A worktree path with both a dot and several separators in it.
    const WORKTREE: &str = "/repos/.worktrees/shprd/m5-watch";

    /// An empty home directory.
    fn home() -> TempDir {
        TempDir::new().unwrap_or_else(|err| panic!("{err}"))
    }

    /// Writes a one-line record `name` under `dir`, returning its path.
    fn touch(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap_or_else(|err| panic!("{err}"));
        let path = dir.join(name);
        std::fs::write(&path, "{}\n").unwrap_or_else(|err| panic!("{err}"));
        path
    }

    #[test]
    fn the_lock_sits_beside_the_event_log() {
        assert_eq!(
            lock_path(Path::new("/repos/shprd/.shprd/events.jsonl")),
            Path::new("/repos/shprd/.shprd/watch.lock")
        );
        // The duplicate is told why it exits, in the words the human reads.
        assert!(
            ALREADY_WATCHING.contains("another watchdog is already running"),
            "{ALREADY_WATCHING}"
        );
    }

    #[test]
    fn only_one_watchdog_claims_one_run() {
        let home = home();
        let log = home.path().join(".shprd").join("events.jsonl");
        let first = claim_run(&log)
            .expect("the first claim is taken")
            .expect("nothing else holds the run");
        assert!(
            claim_run(&log)
                .expect("the second claim is tried")
                .is_none(),
            "the second watchdog steps aside"
        );
        drop(first);
        // Another test in this process may be between `fork` and `exec` right
        // now: the forked child holds a duplicate of the lock file's open file
        // description, and `flock` locks belong to that description, so the
        // lock can outlive `drop(first)` for as long as the child takes to
        // exec. Production never forks mid-claim; only this immediate re-claim
        // is racy, so poll for a bounded time rather than assume the lock dies
        // the instant the file is closed.
        let mut waited_ms = 0;
        assert!(
            loop {
                if claim_run(&log)
                    .expect("a claim after the first is gone")
                    .is_some()
                {
                    break true;
                }
                if waited_ms >= 2_000 {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(10));
                waited_ms += 10;
            },
            "the lock dies with the process that held it"
        );
    }

    #[test]
    fn one_runs_claim_is_not_anothers() {
        let home = home();
        let first = home.path().join("one/.shprd/events.jsonl");
        let second = home.path().join("two/.shprd/events.jsonl");
        let _claimed = claim_run(&first)
            .expect("the first run's claim is taken")
            .expect("nothing else holds it");
        assert!(
            claim_run(&second)
                .expect("the second run's claim is taken")
                .is_some(),
            "a run's watchdog does not keep another run's from starting"
        );
    }

    #[test]
    fn claude_record_slugifies_every_separator_and_dot() {
        let home = home();
        let dir = home
            .path()
            .join(".claude/projects/-repos--worktrees-shprd-m5-watch");
        let path = touch(&dir, "session.jsonl");
        assert_eq!(claude_record(home.path(), Path::new(WORKTREE)), Some(path));
    }

    #[test]
    fn pi_record_slugs_without_the_leading_slash() {
        let home = home();
        let dir = home
            .path()
            .join(".pi/agent/sessions/--repos-.worktrees-shprd-m5-watch--");
        let path = touch(&dir, "session.jsonl");
        assert_eq!(pi_record(home.path(), Path::new(WORKTREE)), Some(path));
    }

    #[test]
    fn both_builders_pick_the_newest_record() {
        let home = home();
        let claude_dir = home
            .path()
            .join(".claude/projects/-repos--worktrees-shprd-m5-watch");
        let pi_dir = home
            .path()
            .join(".pi/agent/sessions/--repos-.worktrees-shprd-m5-watch--");
        touch(&claude_dir, "old.jsonl");
        touch(&pi_dir, "old.jsonl");
        std::thread::sleep(Duration::from_millis(20));
        let claude_new = touch(&claude_dir, "new.jsonl");
        let pi_new = touch(&pi_dir, "new.jsonl");

        assert_eq!(
            claude_record(home.path(), Path::new(WORKTREE)),
            Some(claude_new)
        );
        assert_eq!(pi_record(home.path(), Path::new(WORKTREE)), Some(pi_new));
    }

    #[test]
    fn a_missing_record_directory_answers_none() {
        let home = home();
        assert_eq!(claude_record(home.path(), Path::new(WORKTREE)), None);
        assert_eq!(pi_record(home.path(), Path::new(WORKTREE)), None);
    }

    /// A harness spec for a fake CLI: the tests record the launch, never run
    /// it, so `interactive` is the harmless `sh`.
    fn fake_spec(id: &str) -> HarnessSpec {
        let text = format!(
            r#"
id = "{id}"
name = "Fake {id}"
vendor = "pi"
verified_version = "1.0.0"
dry_patterns = []

[detect]
binary = "{id}"
version_args = ["--version"]
signin_hint = "fake"
signin_args = []

[launch]
interactive = ["sh"]
model_args = ["--model", "{{model}}"]
verified = false

[models]
provider_qualified = false

[records]
kind = "jsonl"
location = "~/.fake/{{session}}.jsonl"
errors = "error"
verified = true

[quota]
source = "none"

[skills]
home_dirs = []
project_dirs = []
"#
        );
        toml::from_str::<HarnessSpec>(&text).unwrap_or_else(|err| panic!("the test spec: {err}"))
    }

    /// A fake spec whose CLI stops at a folder-trust prompt, as claude's does.
    fn trust_spec(id: &str) -> HarnessSpec {
        let mut spec = fake_spec(id);
        spec.blocking_prompts
            .push(shprd_agents::spec::BlockingPrompt {
                name: "folder trust".to_string(),
                pattern: "Is this a project you created or one you trust".to_string(),
                also: Vec::new(),
                lines: None,
                answer: None,
            });
        spec
    }

    /// A repository with one commit, the integration branch, and a home for
    /// briefs and worktrees.
    struct Scratch {
        repo: TempDir,
        home: TempDir,
    }

    impl Scratch {
        fn new() -> Scratch {
            let repo = TempDir::new().unwrap_or_else(|err| panic!("{err}"));
            let home = TempDir::new().unwrap_or_else(|err| panic!("{err}"));
            git_out(repo.path(), &["init", "-q", "-b", "main"]);
            std::fs::write(repo.path().join("README.md"), "scratch\n").unwrap_or_default();
            git_out(repo.path(), &["add", "."]);
            git_out(repo.path(), &["commit", "-q", "-m", "first"]);
            git_out(repo.path(), &["branch", "integration/m5"]);
            Scratch { repo, home }
        }

        fn root(&self) -> &Path {
            self.repo.path()
        }

        fn repo_name(&self) -> String {
            self.root()
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        }

        /// A context with a started run and one task `T1` in its plan.
        fn ctx(&self) -> Ctx {
            let ctx = Ctx::new(self.root().to_path_buf(), Actor::Human, false, true);
            ctx.commit(EventKind::RunStarted {
                run_id: "t1".to_string(),
                repo: self.root().display().to_string(),
                base_branch: "main".to_string(),
                integration_branch: "integration/m5".to_string(),
            })
            .unwrap_or_else(|err| panic!("{err}"));
            ctx.commit(EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "Watch a task".to_string(),
                scope: vec!["crates/shprd".to_string()],
                acceptance: vec!["the watchdog acts".to_string()],
                tags: vec!["rust".to_string()],
                skills: Vec::new(),
                deps: Vec::new(),
            })
            .unwrap_or_else(|err| panic!("{err}"));
            ctx
        }

        /// The environment a watch pass runs in, with `workers` configured.
        fn env<'a>(&self, ctx: &'a Ctx, workers: &[&str]) -> SpawnEnv<'a> {
            let mut base_env = BTreeMap::new();
            base_env.insert("PATH".to_string(), "/usr/bin".to_string());
            let transcript_roots = shprd_agents::transcript::Roots::for_launch(&base_env);
            SpawnEnv {
                ctx,
                layout: Layout::from_settings(self.home.path(), &ctx.root),
                briefs_dir: Layout::from_settings(self.home.path(), &ctx.root).briefs_dir(),
                prompts_dir: shprd_core::prompts::prompts_dir(&self.home.path().join(".config")),
                home: self.home.path().to_path_buf(),
                settings: shprd_core::settings::Loaded::default(),
                run: "t1".to_string(),
                base_branch: "integration/m5".to_string(),
                repo_name: self.repo_name(),
                programs: workers
                    .iter()
                    .map(|id| Program {
                        spec: fake_spec(id),
                        installed: true,
                    })
                    .collect(),
                workers: workers.iter().map(|id| (*id).to_string()).collect(),
                skills: Skills {
                    workers: vec!["tdd".to_string()],
                    ..Skills::default()
                },
                gates: vec!["cargo test --workspace".to_string()],
                catalogs: std::collections::BTreeMap::new(),
                data_dir: shprd_agents::data::DataDir::resolve(Some(self.home.path()), None),
                compat: Vec::new(),
                base_env,
                // No wait: a fake pane that never reports an agent would
                // otherwise stall every test that launches one.
                ready_wait: Duration::ZERO,
                transcript_roots,
            }
        }
    }

    /// Runs one git command in `dir`, returning its trimmed stdout.
    fn git_out(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap_or_else(|err| panic!("git {args:?} failed: {err}"));
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A fake multiplexer holding the coordinator's space.
    ///
    /// A task has no space of its own, so a fixture only has to provide the
    /// repository-level one a person would have opened.
    fn mux_with_workspace(scratch: &Scratch) -> FakeMux {
        let mux = FakeMux::default().with_ready_agent();
        mux.create_space(
            &spawn::repo_space_name(&scratch.repo_name()),
            scratch.root(),
        )
        .unwrap_or_else(|err| panic!("{err}"));
        mux
    }

    /// Spawns the fake `sh` agent on `T1`.
    fn seed(mux: &FakeMux, env: &SpawnEnv<'_>) {
        let request = SpawnRequest {
            task: "T1".to_string(),
            agent: Some("sh".to_string()),
            effort: None,
        };
        spawn::spawn(mux, env, &request).unwrap_or_else(|err| panic!("{err}"));
    }

    /// The tab id `T1`'s first attempt recorded.
    fn tab_id(env: &SpawnEnv<'_>) -> String {
        tab_id_of(env, 1)
    }

    /// The tab id `T1`'s attempt `attempt` recorded.
    fn tab_id_of(env: &SpawnEnv<'_>, attempt: u32) -> String {
        let record = spawn::tab_path(&env.briefs_dir, &env.run, "T1", attempt);
        std::fs::read_to_string(record)
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    /// The pane the tab `tab` holds, in whichever space the task made.
    fn pane_of_tab(mux: &FakeMux, scratch: &Scratch, tab: &str) -> PaneId {
        let _ = scratch;
        spawn::all_handles(mux)
            .unwrap_or_default()
            .into_iter()
            .find(|listed| listed.id.as_str() == tab)
            .unwrap_or_else(|| panic!("no tab {tab}"))
            .root_pane
    }

    /// True when `kind` is a hand-off.
    fn is_handoff(kind: &EventKind) -> bool {
        matches!(kind, EventKind::HandedOff { .. })
    }

    /// True when `kind` is an escalation.
    fn is_escalation(kind: &EventKind) -> bool {
        matches!(kind, EventKind::Escalated { .. })
    }

    /// True when `kind` is an escalation that parks a watch.
    fn is_parking(kind: &EventKind) -> bool {
        matches!(
            kind,
            EventKind::Escalated { body, .. } if ParkReason::of_body(body).is_some()
        )
    }

    /// How many events in `fresh` match `wanted`.
    fn count(fresh: &[Event], wanted: fn(&EventKind) -> bool) -> usize {
        fresh.iter().filter(|event| wanted(&event.kind)).count()
    }

    /// Closes the attempt's tab - the host's way of saying the worker's process
    /// is gone - and returns the events the next tick appended.
    fn one_exit(
        watcher: &mut Watcher,
        ctx: &Ctx,
        env: &SpawnEnv<'_>,
        mux: &FakeMux,
        attempt: u32,
        now: u64,
    ) -> Vec<Event> {
        let before = events(ctx).len();
        let tab = shprd_mux::TabId::new(tab_id_of(env, attempt));
        match mux.close_tab(&tab) {
            Ok(()) | Err(shprd_mux::MuxError::NotFound { .. }) => {}
            Err(err) => panic!("{err}"),
        }
        watcher
            .tick(mux, env, now)
            .unwrap_or_else(|err| panic!("{err}"));
        events(ctx)[before..].to_vec()
    }

    /// The events the run log holds now.
    fn events(ctx: &Ctx) -> Vec<Event> {
        ctx.load_owned()
            .unwrap_or_else(|err| panic!("{err}"))
            .1
            .to_vec()
    }

    /// True when `fresh` holds an event matching `wanted`.
    fn appended(fresh: &[Event], wanted: fn(&EventKind) -> bool) -> bool {
        fresh.iter().any(|event| wanted(&event.kind))
    }

    /// Commits `T1` through a spawn and a report, then asks for a review: the
    /// state the watchdog's review pass is written for.
    fn awaiting_review_task(ctx: &Ctx) {
        ctx.commit(EventKind::Spawned {
            task: "T1".to_string(),
            attempt: 1,
            agent: "codex".to_string(),
            model: None,
            worktree: "/tmp/wt".to_string(),
            branch: "feature/x".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::Reported {
            task: "T1".to_string(),
            attempt: 1,
            status: ReportStatus::Completed,
            summary: "did it".to_string(),
            tests: Vec::new(),
            checks: vec![shprd_core::event::CheckReport::passed(
                "tests",
                "cargo test",
            )],
            changed_paths: Vec::new(),
            commit: None,
            skills_used: Vec::new(),
            proofs: Vec::new(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::ReviewRequested {
            task: "T1".to_string(),
            attempt: 1,
            reviewer: "codex".to_string(),
            degraded: false,
            note: None,
            head: None,
        })
        .unwrap_or_else(|err| panic!("{err}"));
    }

    /// Writes `T1`'s `findings.json`, optionally aged past the settle window.
    fn write_findings(
        env: &SpawnEnv<'_>,
        _scratch: &Scratch,
        text: &str,
        age: Duration,
    ) -> PathBuf {
        let dir = env.layout.reviews_root();
        let path = review::findings_path(&dir, &env.run, "T1", 1);
        std::fs::create_dir_all(path.parent().unwrap_or(&dir))
            .unwrap_or_else(|err| panic!("{err}"));
        std::fs::write(&path, text).unwrap_or_else(|err| panic!("{err}"));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap_or_else(|err| panic!("{err}"));
        // A settled file was written after the review was requested: a
        // future mtime reads as settled and is never before the request.
        let written = if age >= shprd_core::review::FINDINGS_SETTLE {
            SystemTime::now() + Duration::from_secs(60)
        } else {
            SystemTime::now() - age
        };
        file.set_modified(written)
            .unwrap_or_else(|err| panic!("{err}"));
        path
    }

    /// The events one tick appended, starting from the log's current length.
    fn tick_events(
        watcher: &mut Watcher,
        ctx: &Ctx,
        env: &SpawnEnv<'_>,
        now: u64,
    ) -> (Vec<String>, Vec<Event>) {
        let before = events(ctx).len();
        let mux = FakeMux::default();
        let lines = watcher
            .tick(&mux, env, now)
            .unwrap_or_else(|err| panic!("{err}"));
        (lines, events(ctx)[before..].to_vec())
    }

    /// A5: a quiet agent the host still calls working (a long test run with a
    /// static screen) is never marked dry or handed off for its silence.
    #[test]
    fn a_quiet_working_agent_is_never_dried_or_handed_off() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh", "pi"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let pane = pane_of_tab(&mux, &scratch, &tab_id(&env));
        mux.set_screen(&pane, "step 1\nstep 2\n");
        mux.set_state(&pane, AgentState::Working);

        let mut watcher = Watcher::new(Policy::default());
        let t0 = 1_700_000_000_000u64;
        for step in 0..=60u64 {
            watcher
                .tick(&mux, &env, t0 + 10_000 * step)
                .unwrap_or_else(|err| panic!("{err}"));
        }
        let log = events(&ctx);
        assert!(
            !appended(&log, |kind| matches!(
                kind,
                EventKind::Dry { .. } | EventKind::HandedOff { .. }
            )),
            "ten silent minutes of work dried or handed off the agent"
        );
    }

    /// A worker the host calls idle is the one stall the silence rule cannot
    /// see: nothing moves, no record errors, and no screen pattern matches.
    /// Past the idle ceiling the attempt is escalated once, naming the task and
    /// the fact, and the notice the orchestrator gets says the same.
    #[test]
    fn an_idle_worker_that_never_reports_is_escalated() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh", "pi"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        // A coordinator to tell, so the notice has somewhere to go: the point of
        // the assertion below is that it is told, not that it is printed.
        record_orchestrator(&mux, &ctx, &scratch);
        let pane = pane_of_tab(&mux, &scratch, &tab_id(&env));
        mux.set_screen(&pane, "> ");
        mux.set_state(&pane, AgentState::Idle);

        let policy = Policy::default();
        let limit = policy.suspect_after_ms * IDLE_REPORT_FACTOR;
        let mut watcher = Watcher::new(policy);
        let t0 = 1_700_000_000_000u64;
        let mut escalated_at = None;
        for step in 0..=(limit / 10_000 + 5) {
            let now = t0 + 10_000 * step;
            let before = events(&ctx).len();
            let lines = watcher
                .tick(&mux, &env, now)
                .unwrap_or_else(|err| panic!("{err}"));
            let log = events(&ctx);
            let fresh = &log[before..];
            if !appended(fresh, is_escalation) {
                continue;
            }
            escalated_at = Some(now);
            let bodies: Vec<&String> = fresh
                .iter()
                .filter_map(|event| match &event.kind {
                    EventKind::Escalated { task, body, .. } => {
                        assert_eq!(task.as_deref(), Some("T1"), "the escalation names T1");
                        Some(body)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                bodies.len(),
                1,
                "one escalation, not one per tick: {fresh:?}"
            );
            assert!(
                bodies[0].contains("idle, no report"),
                "the reason says what was seen: {}",
                bodies[0]
            );
            // The orchestrator is told the same thing, not left to guess.
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("ask the human") && line.contains("idle, no report")),
                "the notice must name the idle worker: {lines:?}"
            );
            break;
        }
        assert_eq!(
            escalated_at,
            Some(t0 + limit + 10_000),
            "the escalation lands one tick past two suspect windows"
        );
        assert_eq!(
            count(&events(&ctx), is_escalation),
            1,
            "the attempt is escalated exactly once"
        );
        assert_eq!(
            count(&events(&ctx), |kind| matches!(kind, EventKind::Dry { .. })),
            0,
            "a stopped agent is not a dry program"
        );

        // Further ticks change nothing: the task is a human's now.
        let before = events(&ctx).len();
        watcher
            .tick(&mux, &env, t0 + limit + 20_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            events(&ctx).len(),
            before,
            "an escalated attempt is not escalated again"
        );
    }

    /// A task a human dropped is nobody's to watch.
    ///
    /// Its attempt is over by decision, not by a lost worker, so the watchdog
    /// must not hand it off, dry its agent or escalate a pane that is gone.
    #[test]
    fn a_dropped_task_is_not_watched() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh", "pi"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let tab = tab_id(&env);
        let pane = pane_of_tab(&mux, &scratch, &tab);
        mux.set_state(&pane, AgentState::Working);
        // The worker's pane is gone, which for a live task is a hand-off.
        mux.close_tab(&shprd_mux::TabId::new(tab))
            .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::TaskDropped {
            task: "T1".to_string(),
            reason: "not needed after all".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));

        let before = events(&ctx).len();
        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let log = events(&ctx);
        let fresh = &log[before..];
        assert!(
            !appended(fresh, |kind| matches!(
                kind,
                EventKind::Dry { .. } | EventKind::HandedOff { .. } | EventKind::Spawned { .. }
            )),
            "a dropped task is not handed off or its agent dried: {fresh:?}"
        );
        assert!(
            !appended(fresh, is_escalation),
            "a dropped task raises no escalation: {fresh:?}"
        );
    }

    /// A pane the host closed is a lost worker, not an unusable agent: the next
    /// tick hands the task to a fresh process of the same agent, and nothing is
    /// marked dry, so a one-agent roster is not dead-ended.
    #[test]
    fn a_closed_pane_is_handed_off_to_the_same_agent_and_dries_nothing() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh", "pi"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let tab = tab_id(&env);
        let pane = pane_of_tab(&mux, &scratch, &tab);
        mux.set_state(&pane, AgentState::Working);

        let mut watcher = Watcher::new(Policy::default());
        let t0 = 1_700_000_000_000u64;
        watcher
            .tick(&mux, &env, t0)
            .unwrap_or_else(|err| panic!("{err}"));
        mux.close_tab(&shprd_mux::TabId::new(tab))
            .unwrap_or_else(|err| panic!("{err}"));

        let before = events(&ctx).len();
        watcher
            .tick(&mux, &env, t0 + 10_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let log = events(&ctx);
        let fresh = &log[before..];
        assert!(
            !appended(fresh, |kind| matches!(kind, EventKind::Dry { .. })),
            "a closed pane is a lost worker, not a dry program"
        );
        let handoffs: Vec<&EventKind> = fresh
            .iter()
            .map(|event| &event.kind)
            .filter(|kind| matches!(kind, EventKind::HandedOff { .. }))
            .collect();
        assert_eq!(handoffs.len(), 1, "a closed pane hands the task off once");
        match handoffs[0] {
            EventKind::HandedOff {
                from_agent,
                to_agent,
                reason,
                ..
            } => {
                assert_eq!(from_agent, to_agent, "a fresh process of the same agent");
                assert_eq!(reason.as_deref(), Some("agent process exited"));
            }
            other => panic!("not a hand-off: {other:?}"),
        }
    }

    /// A worker that dies every time is not replaced for ever: once the
    /// policy's exit budget is spent the watchdog asks a human, because a
    /// fourth identical attempt would only die the same way. The roster here
    /// holds one agent, which is the case a dry program used to dead-end.
    #[test]
    fn a_worker_that_keeps_dying_escalates_instead_of_looping() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let policy = Policy::default();
        let t0 = 1_700_000_000_000u64;
        let mut watcher = Watcher::new(policy.clone());

        let mut handoffs = 0;
        let mut escalations = 0;
        for round in 0..=policy.exit_budget {
            // Each round's worker dies before it does anything.
            let tab = tab_id(&env);
            mux.close_tab(&shprd_mux::TabId::new(tab))
                .unwrap_or_else(|err| panic!("{err}"));
            let before = events(&ctx).len();
            watcher
                .tick(&mux, &env, t0 + 10_000 * round as u64)
                .unwrap_or_else(|err| panic!("{err}"));
            let log = events(&ctx);
            let fresh = &log[before..];
            handoffs += fresh
                .iter()
                .filter(|event| matches!(event.kind, EventKind::HandedOff { .. }))
                .count();
            escalations += fresh
                .iter()
                .filter(|event| matches!(event.kind, EventKind::Escalated { .. }))
                .count();
            assert!(
                !appended(fresh, |kind| matches!(kind, EventKind::Dry { .. })),
                "a lost worker never dries the agent"
            );
        }
        assert_eq!(
            handoffs, policy.exit_budget,
            "the budget's worth of exits is still replaced silently"
        );
        assert_eq!(escalations, 1, "the exit past the budget escalates");
    }

    /// A worker that keeps dying with no report is recorded as stopped, so the
    /// board stops saying Working, the slot is free and a restart is allowed.
    #[test]
    fn a_dead_worker_that_never_reported_is_recorded_as_stopped() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let policy = Policy::default();
        let t0 = 1_700_000_000_000u64;
        let mut watcher = Watcher::new(policy.clone());
        for round in 0..=policy.exit_budget {
            let fresh = one_exit(
                &mut watcher,
                &ctx,
                &env,
                &mux,
                1,
                t0 + 10_000 * round as u64,
            );
            assert_eq!(
                count(&fresh, |kind| matches!(kind, EventKind::TaskStopped { .. })),
                1,
                "every exit with no report is stopped in the pass that sees it: {fresh:?}"
            );
        }
        let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(state.tasks["T1"].status, TaskStatus::Failed);
        assert!(!state.tasks["T1"].attempts[0].worktree.is_empty());
        let later = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0 + 100_000);
        assert!(later.is_empty(), "nothing more is decided: {later:?}");
    }

    /// A worker that handed in and then ended is the engine's to review, not a
    /// lost attempt: nothing is stopped.
    #[test]
    fn a_pane_gone_after_a_report_is_not_stopped() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        ctx.commit(EventKind::Reported {
            task: "T1".to_string(),
            attempt: 1,
            status: ReportStatus::Completed,
            summary: "did it".to_string(),
            tests: Vec::new(),
            checks: vec![shprd_core::event::CheckReport::passed(
                "tests",
                "cargo test",
            )],
            changed_paths: Vec::new(),
            commit: None,
            skills_used: Vec::new(),
            proofs: Vec::new(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let mut watcher = Watcher::new(Policy::default());
        let t0 = 1_700_000_000_000u64;
        for round in 0..5u64 {
            let fresh = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0 + 10_000 * round);
            assert_eq!(
                count(&fresh, |kind| matches!(kind, EventKind::TaskStopped { .. })),
                0,
                "{fresh:?}"
            );
        }
        let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        assert_ne!(state.tasks["T1"].status, TaskStatus::Failed);
    }

    /// The exit streak is the log's, not a counter in memory: a watchdog that
    /// restarts must not hand off an attempt whose budget is already spent.
    #[test]
    fn a_restarted_watcher_escalates_an_attempt_the_log_already_spent() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let policy = Policy::default();
        let t0 = 1_700_000_000_000u64;

        for round in 0..policy.exit_budget {
            // Every round is a fresh watchdog: no memory but the log's.
            let mut watcher = Watcher::new(policy.clone());
            let fresh = one_exit(
                &mut watcher,
                &ctx,
                &env,
                &mux,
                1,
                t0 + 10_000 * round as u64,
            );
            assert_eq!(
                count(&fresh, is_handoff),
                1,
                "exit {} is still replaced silently",
                round + 1
            );
            assert_eq!(count(&fresh, is_escalation), 0);
        }

        let mut watcher = Watcher::new(policy.clone());
        let fresh = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0 + 100_000);
        assert_eq!(
            count(&fresh, is_handoff),
            0,
            "the budget the log already spent is not handed off again"
        );
        assert_eq!(
            count(&fresh, is_escalation),
            1,
            "the exit past the budget escalates, restart or not"
        );
    }

    /// A restarted watchdog reads the escalation its predecessor recorded and
    /// leaves the attempt alone: one escalation per attempt, not one per run.
    #[test]
    fn a_restarted_watcher_does_nothing_for_an_attempt_the_log_escalated() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let policy = Policy::default();
        let t0 = 1_700_000_000_000u64;

        let mut spent = 0;
        for round in 0..=policy.exit_budget {
            let mut watcher = Watcher::new(policy.clone());
            let fresh = one_exit(
                &mut watcher,
                &ctx,
                &env,
                &mux,
                1,
                t0 + 10_000 * round as u64,
            );
            spent += count(&fresh, is_escalation);
        }
        assert_eq!(spent, 1, "the attempt escalates once");

        for step in 0..2 {
            let mut watcher = Watcher::new(policy.clone());
            let fresh = one_exit(
                &mut watcher,
                &ctx,
                &env,
                &mux,
                1,
                t0 + 100_000 + 10_000 * step,
            );
            assert!(
                fresh.is_empty(),
                "a restarted watchdog retried an escalated attempt: {fresh:?}"
            );
        }
    }

    /// F4: a first worker whose terminal exits about 3 s after it spawned is
    /// recorded as a failed attempt with its exit code and last screen lines,
    /// the task is no longer Working, and nothing is handed off in silence.
    #[test]
    fn a_worker_that_exits_three_seconds_after_spawn_is_a_failed_attempt() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let pane = pane_of_tab(&mux, &scratch, &tab_id(&env));
        mux.set_exited(&pane, Some(127));
        let started = worker_started_at_ms(&events(&ctx), "T1", 1);

        let mut watcher = Watcher::new(Policy::default());
        let before = events(&ctx).len();
        watcher
            .tick(&mux, &env, started + 3_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let fresh = events(&ctx)[before..].to_vec();
        assert_eq!(count(&fresh, is_handoff), 0, "{fresh:?}");
        let summary = fresh.iter().find_map(|event| match &event.kind {
            EventKind::Reported {
                status: ReportStatus::Failed,
                summary,
                ..
            } => Some(summary.clone()),
            _ => None,
        });
        let summary = summary.unwrap_or_else(|| panic!("no failed report: {fresh:?}"));
        assert!(summary.contains("exit 127"), "{summary}");
        let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            state.tasks.get("T1").map(|task| task.status),
            Some(TaskStatus::Failed)
        );

        // Nothing more is recorded on the next pass.
        let before = events(&ctx).len();
        watcher
            .tick(&mux, &env, started + 8_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(events(&ctx).len(), before);
    }

    /// A hand-off that fails is one escalation, not one a tick: the watch parks
    /// and only a change in the log sets it going again.
    #[test]
    fn a_failed_hand_off_escalates_once_and_parks() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        // The one worker in the roster is dry, so no hand-off can be made.
        ctx.commit(EventKind::Dry {
            agent: "sh".to_string(),
            reason: "quota".to_string(),
            reset_at_ms: None,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let policy = Policy::default();
        let t0 = 1_700_000_000_000u64;

        let mut watcher = Watcher::new(policy.clone());
        let first = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0);
        assert_eq!(count(&first, is_handoff), 0, "no worker could take over");
        let ours = first
            .iter()
            .filter(|event| {
                matches!(&event.kind, EventKind::Escalated { body, .. }
                    if ParkReason::of_body(body) == Some(ParkReason::HandoffFailed))
            })
            .count();
        assert_eq!(ours, 1, "the failed hand-off records one escalation");

        for step in 1..4u64 {
            let mut restarted = Watcher::new(policy.clone());
            let fresh = one_exit(&mut restarted, &ctx, &env, &mux, 1, t0 + 10_000 * step);
            assert!(
                fresh.is_empty(),
                "a parked watch retried the hand-off: {fresh:?}"
            );
        }

        // A human re-admits the agent and retries the hand-off by hand: that is
        // the change the parking waits for.
        ctx.commit(EventKind::Available {
            agent: "sh".to_string(),
            reason: "quota reset".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::HandedOff {
            to_model: None,
            task: "T1".to_string(),
            from_agent: "sh".to_string(),
            to_agent: "sh".to_string(),
            checkpoint: "c0".to_string(),
            reason: Some("a human retried the hand-off".to_string()),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let mut restarted = Watcher::new(policy.clone());
        let fresh = one_exit(&mut restarted, &ctx, &env, &mux, 1, t0 + 100_000);
        assert_eq!(
            count(&fresh, is_handoff),
            1,
            "a hand-off since the escalation un-parks the watch"
        );
        assert_eq!(count(&fresh, is_escalation), 0);
    }

    /// A hand-off that moves the task to another worker moves the watch with
    /// it: the next tick reads the new pane, and the new worker's exit is what
    /// is handed off, not the old worker's again.
    #[test]
    fn a_dry_hand_off_moves_the_watch_to_the_new_agent() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = dry_sh_env(&scratch, &ctx);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let pane = pane_of_tab(&mux, &scratch, &tab_id(&env));
        mux.set_screen(&pane, "step 1\nusage limit reached\n");
        mux.set_state(&pane, AgentState::Idle);
        let policy = Policy::default();
        let t0 = 1_700_000_000_000u64;
        let mut watcher = Watcher::new(policy.clone());

        // A spent allowance takes `sh` out of play and hands the task to `pi`.
        let mut handed_to = None;
        for step in 0..=30u64 {
            let before = events(&ctx).len();
            watcher
                .tick(&mux, &env, t0 + 10_000 * step)
                .unwrap_or_else(|err| panic!("{err}"));
            let log = events(&ctx);
            if let Some(EventKind::HandedOff { to_agent, .. }) = log[before..]
                .iter()
                .map(|event| &event.kind)
                .find(|kind| matches!(kind, EventKind::HandedOff { .. }))
            {
                handed_to = Some(to_agent.clone());
                break;
            }
        }
        assert_eq!(
            handed_to.as_deref(),
            Some("pi"),
            "the dry worker is replaced"
        );

        // The new worker's pane goes away: the watch acts on it, in the new
        // agent's name, and the streak is what the log counts for the attempt.
        let fresh = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0 + 400_000);
        assert_eq!(count(&fresh, is_handoff), 1, "{fresh:?}");
        assert_eq!(count(&fresh, is_escalation), 0);
        match fresh
            .iter()
            .map(|event| &event.kind)
            .find(|kind| matches!(kind, EventKind::HandedOff { .. }))
        {
            Some(EventKind::HandedOff {
                from_agent,
                to_agent,
                reason,
                ..
            }) => {
                assert_eq!(from_agent, "pi", "the pane that went away is pi's");
                assert_eq!(to_agent, "pi", "a fresh process of the same agent");
                assert_eq!(reason.as_deref(), Some(EXIT_REASON));
            }
            other => panic!("not a hand-off: {other:?}"),
        }
        assert!(
            watcher
                .watches
                .contains_key(&(String::from("T1"), 1, String::from("pi"))),
            "the watch stays on the attempt's current worker"
        );
    }

    /// The parking is the log's, so one watchdog that keeps running has to be
    /// un-parked by a human's retry: a restart used to be the only thing that
    /// cleared the escalation, and a running watch stayed parked for good.
    #[test]
    fn a_human_hand_off_unparks_a_running_watch() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        // The roster's one worker is dry, so the first hand-off cannot be made.
        ctx.commit(EventKind::Dry {
            agent: "sh".to_string(),
            reason: "quota".to_string(),
            reset_at_ms: None,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let policy = Policy::default();
        let t0 = 1_700_000_000_000u64;

        // One watcher for the whole test: no restart may be what sets it going.
        let mut watcher = Watcher::new(policy.clone());
        let first = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0);
        assert_eq!(count(&first, is_handoff), 0, "no worker could take over");
        let parked_escalations = |fresh: &[Event]| {
            fresh
                .iter()
                .filter(|event| {
                    matches!(&event.kind, EventKind::Escalated { body, .. }
                        if ParkReason::of_body(body) == Some(ParkReason::HandoffFailed))
                })
                .count()
        };
        assert_eq!(parked_escalations(&first), 1, "the failure escalates once");

        for step in 1..3u64 {
            let fresh = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0 + 10_000 * step);
            assert!(
                fresh.is_empty(),
                "a parked watch retried the hand-off: {fresh:?}"
            );
        }

        // A human re-admits the agent and carries the hand-off out by hand.
        ctx.commit(EventKind::Available {
            agent: "sh".to_string(),
            reason: "quota reset".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::HandedOff {
            to_model: None,
            task: "T1".to_string(),
            from_agent: "sh".to_string(),
            to_agent: "sh".to_string(),
            checkpoint: "c0".to_string(),
            reason: Some("a human retried the hand-off".to_string()),
        })
        .unwrap_or_else(|err| panic!("{err}"));

        // The new worker's grace is the log's, not the parking's: a pane that
        // has not answered yet is not the newcomer's exit.
        let handoff_at = events(&ctx)
            .last()
            .map(|event| event.at_ms)
            .unwrap_or_else(|| panic!("the log lost the human's hand-off"));
        let before = events(&ctx).len();
        watcher
            .tick(&mux, &env, handoff_at + 1_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let early = events(&ctx)[before..].to_vec();
        assert!(
            early.is_empty(),
            "a hand-off's grace is measured from the log: {early:?}"
        );

        let fresh = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0 + 100_000);
        assert_eq!(
            count(&fresh, is_handoff),
            1,
            "the running watch monitors the new worker again"
        );
        assert_eq!(parked_escalations(&fresh), 0, "the parking was lifted");
    }

    /// A spent exit budget parks the watch, and a human re-spawning the
    /// attempt is what sets it going again while that watchdog keeps running.
    #[test]
    fn a_new_spawn_unparks_a_running_watch() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let policy = Policy::default();
        let t0 = 1_700_000_000_000u64;
        let mut watcher = Watcher::new(policy.clone());

        let mut escalations = 0;
        for round in 0..=policy.exit_budget {
            let fresh = one_exit(
                &mut watcher,
                &ctx,
                &env,
                &mux,
                1,
                t0 + 10_000 * round as u64,
            );
            escalations += count(&fresh, is_escalation);
        }
        assert_eq!(escalations, 1, "the exit past the budget escalates");

        let parked = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0 + 100_000);
        assert!(
            parked.is_empty(),
            "a parked watch kept deciding: {parked:?}"
        );

        // A human gives up on the attempt and spawns the next one: the log now
        // holds a worker newer than the escalation, so the watchdog watches
        // again instead of staying parked.
        // The stop the watchdog recorded already left the attempt Failed.
        // The human also clears the dead attempt's worktree and branch.
        let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        let dead = &state.tasks["T1"].attempts[0];
        std::fs::remove_dir_all(&dead.worktree).unwrap_or_else(|err| panic!("{err}"));
        git_out(scratch.root(), &["worktree", "prune"]);
        git_out(scratch.root(), &["branch", "-D", &dead.branch]);
        for (kind, name) in [
            (ResourceKind::Worktree, dead.worktree.clone()),
            (ResourceKind::Branch, dead.branch.clone()),
        ] {
            ctx.commit(EventKind::Resource {
                action: ResourceAction::Removed,
                kind,
                name,
                task: Some("T1".to_string()),
            })
            .unwrap_or_else(|err| panic!("{err}"));
        }
        let request = SpawnRequest {
            task: "T1".to_string(),
            agent: Some("sh".to_string()),
            effort: None,
        };
        spawn::spawn(&mux, &env, &request).unwrap_or_else(|err| panic!("{err}"));

        let fresh = one_exit(&mut watcher, &ctx, &env, &mux, 2, t0 + 110_000);
        assert_eq!(
            count(&fresh, is_handoff),
            1,
            "the new worker's exit is handed off, not parked: {fresh:?}"
        );

        // The fresh attempt's streak started at its spawn, so the rest of its
        // budget is still there to spend before a human is asked again.
        let mut quiet = 0;
        for round in 1..policy.exit_budget {
            let fresh = one_exit(
                &mut watcher,
                &ctx,
                &env,
                &mux,
                2,
                t0 + 120_000 + 10_000 * round as u64,
            );
            quiet += count(&fresh, is_handoff);
            assert_eq!(
                count(&fresh, is_escalation),
                0,
                "the new attempt's budget is whole: {fresh:?}"
            );
        }
        assert_eq!(
            quiet,
            policy.exit_budget - 1,
            "its budget is spent, not cut"
        );
        let spent = one_exit(&mut watcher, &ctx, &env, &mux, 2, t0 + 200_000);
        assert_eq!(
            count(&spent, is_escalation),
            1,
            "the new attempt's own budget ends it: {spent:?}"
        );
    }

    /// A spent exit budget parks the watch. A human handing the same attempt to
    /// another worker lifts the parking and gives that worker a whole budget:
    /// the streak starts over at the human's hand-off, not three exits in. One
    /// watcher runs throughout, and the log gives a restarted one the same
    /// answer.
    #[test]
    fn a_human_hand_off_after_a_spent_budget_starts_a_fresh_streak() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let policy = Policy::default();
        let t0 = 1_700_000_000_000u64;
        let mut watcher = Watcher::new(policy.clone());

        let mut escalations = 0;
        for round in 0..=policy.exit_budget {
            let fresh = one_exit(
                &mut watcher,
                &ctx,
                &env,
                &mux,
                1,
                t0 + 10_000 * round as u64,
            );
            escalations += count(&fresh, is_parking);
        }
        assert_eq!(escalations, 1, "the exit past the budget escalates");
        let parked = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0 + 100_000);
        assert!(
            parked.is_empty(),
            "a parked watch kept deciding: {parked:?}"
        );

        // A human carries the hand-off out by hand: same attempt, new worker.
        ctx.commit(EventKind::HandedOff {
            to_model: None,
            task: "T1".to_string(),
            from_agent: "sh".to_string(),
            to_agent: "sh".to_string(),
            checkpoint: "c0".to_string(),
            reason: Some("a human handed it to a new worker".to_string()),
        })
        .unwrap_or_else(|err| panic!("{err}"));

        let mut handed = 0;
        for round in 0..policy.exit_budget {
            let fresh = one_exit(
                &mut watcher,
                &ctx,
                &env,
                &mux,
                1,
                t0 + 110_000 + 10_000 * round as u64,
            );
            handed += count(&fresh, is_handoff);
            assert_eq!(
                count(&fresh, is_parking),
                0,
                "the newcomer's budget is fresh: {fresh:?}"
            );
        }
        assert_eq!(
            handed, policy.exit_budget,
            "each of that budget's exits is handed off"
        );
        let spent = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0 + 200_000);
        assert_eq!(
            count(&spent, is_parking),
            1,
            "its own budget is what ends the attempt: {spent:?}"
        );

        // The parking and the streak are the log's, so a restarted watchdog
        // neither escalates again nor spends a budget the newcomer did not.
        let mut restarted = Watcher::new(policy.clone());
        let after = one_exit(&mut restarted, &ctx, &env, &mux, 1, t0 + 300_000);
        assert!(
            after.is_empty(),
            "a restarted watchdog kept deciding: {after:?}"
        );
    }

    /// Only a spawn or a hand-off lifts a parking. An escalation about anything
    /// else is a human's to answer, so it leaves the watch parked, whether the
    /// watchdog kept running or was restarted.
    #[test]
    fn a_non_parking_escalation_leaves_the_watch_parked() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        // The roster's one worker is dry, so the first hand-off cannot be made.
        ctx.commit(EventKind::Dry {
            agent: "sh".to_string(),
            reason: "quota".to_string(),
            reset_at_ms: None,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let policy = Policy::default();
        let t0 = 1_700_000_000_000u64;
        let mut watcher = Watcher::new(policy.clone());

        let first = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0);
        assert_eq!(count(&first, is_handoff), 0, "no worker could take over");
        assert_eq!(count(&first, is_parking), 1, "the failure parks the watch");

        // An escalation about the dry agent lands in the log afterwards: it
        // asks a human for something else and is not a parking.
        ctx.commit(EventKind::Escalated {
            task: Some("T1".to_string()),
            body: "sh agent is dry: the quota is gone".to_string(),
            default_action: String::from("pick the task up by hand"),
        })
        .unwrap_or_else(|err| panic!("{err}"));

        let running = one_exit(&mut watcher, &ctx, &env, &mux, 1, t0 + 10_000);
        assert!(
            running.is_empty(),
            "a non-parking escalation un-parked a running watch: {running:?}"
        );
        let mut restarted = Watcher::new(policy.clone());
        let fresh = one_exit(&mut restarted, &ctx, &env, &mux, 1, t0 + 20_000);
        assert!(
            fresh.is_empty(),
            "a non-parking escalation un-parked a restarted watch: {fresh:?}"
        );

        // A human's hand-off still lifts it: the rule is the newest event, not
        // the number of escalations the log holds.
        ctx.commit(EventKind::Available {
            agent: "sh".to_string(),
            reason: "quota reset".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::HandedOff {
            to_model: None,
            task: "T1".to_string(),
            from_agent: "sh".to_string(),
            to_agent: "sh".to_string(),
            checkpoint: "c0".to_string(),
            reason: Some("a human handed it on".to_string()),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let lifted = one_exit(&mut restarted, &ctx, &env, &mux, 1, t0 + 200_000);
        assert_eq!(
            count(&lifted, is_handoff),
            1,
            "a hand-off after the parking is watched: {lifted:?}"
        );
        assert_eq!(count(&lifted, is_escalation), 0);
    }

    /// One rule decides whether a watch is parked: the newest event among a
    /// task's spawns, hand-offs and parking escalations says so, and the kinds
    /// of event that say nothing about a parking are not consulted at all.
    #[test]
    fn the_rule_reads_the_newest_parking_event_of_the_task() {
        let dealt = |seq: u64, kind: EventKind| Event {
            seq,
            at_ms: 1_700_000_000_000 + seq,
            actor: Actor::Engine,
            kind,
        };
        let spawned = |seq: u64| {
            dealt(
                seq,
                EventKind::Spawned {
                    task: "T1".to_string(),
                    attempt: 1,
                    agent: "sh".to_string(),
                    model: None,
                    worktree: "/wt/T1".to_string(),
                    branch: "feature/t1".to_string(),
                },
            )
        };
        let handed_off = |seq: u64, reason: &str| {
            dealt(
                seq,
                EventKind::HandedOff {
                    to_model: None,
                    task: "T1".to_string(),
                    from_agent: "sh".to_string(),
                    to_agent: "pi".to_string(),
                    checkpoint: "c0".to_string(),
                    reason: Some(reason.to_string()),
                },
            )
        };
        let parked_by = |seq: u64, why: ParkReason| {
            dealt(
                seq,
                EventKind::Escalated {
                    task: Some("T1".to_string()),
                    body: format!("sh {}: something went wrong", why.marker()),
                    default_action: "pick the task up by hand".to_string(),
                },
            )
        };
        let other_escalation = |seq: u64| {
            dealt(
                seq,
                EventKind::Escalated {
                    task: Some("T1".to_string()),
                    body: "sh agent is dry: quota".to_string(),
                    default_action: "pick the task up by hand".to_string(),
                },
            )
        };
        let other_task = dealt(
            90,
            EventKind::Escalated {
                task: Some("T2".to_string()),
                body: format!("sh {}: not T1's business", ParkReason::ExitBudget.marker()),
                default_action: "pick the task up by hand".to_string(),
            },
        );

        // Nothing has happened: nothing parks.
        assert_eq!(parked(&[], "T1"), None);

        // A spawn, an exit hand-off, then the exit budget's escalation.
        let events = vec![
            spawned(1),
            handed_off(2, EXIT_REASON),
            parked_by(3, ParkReason::ExitBudget),
        ];
        assert_eq!(
            parked(&events, "T1"),
            Some((1_700_000_000_003, ParkReason::ExitBudget)),
            "the exit budget's escalation parks the watch"
        );

        // An escalation about a dry agent is not a parking and does not touch
        // the rule: parked stays parked, whatever else the log records.
        let mut events = events;
        events.push(other_escalation(4));
        assert_eq!(
            parked(&events, "T1"),
            Some((1_700_000_000_003, ParkReason::ExitBudget)),
            "only a later spawn or hand-off lifts a parking"
        );

        // A human handing the task to a fresh worker lifts it: the hand-off is
        // newer than the escalation, whatever the attempt was doing before.
        events.push(handed_off(5, "a human did it by hand"));
        assert_eq!(parked(&events, "T1"), None, "a hand-off lifts the parking");

        // A failed hand-off parks in its own right, and a new attempt's spawn
        // is what lifts it.
        events.push(parked_by(6, ParkReason::HandoffFailed));
        assert_eq!(
            parked(&events, "T1"),
            Some((1_700_000_000_006, ParkReason::HandoffFailed))
        );
        events.push(spawned(7));
        assert_eq!(parked(&events, "T1"), None, "a new attempt is watched");

        // Another task's parking is not this task's.
        events.push(other_task);
        assert_eq!(parked(&events, "T1"), None);
    }

    /// The streak and the escalation belong to their attempt, not their task:
    /// the next attempt starts from zero and is watched again, which is what
    /// un-parks a watch.
    #[test]
    fn a_new_attempt_starts_with_no_streak_and_no_escalation() {
        let dealt = |seq: u64, kind: EventKind| Event {
            seq,
            at_ms: 1_700_000_000_000 + seq,
            actor: Actor::Human,
            kind,
        };
        let spawned = |seq: u64, attempt: u32| {
            dealt(
                seq,
                EventKind::Spawned {
                    task: "T1".to_string(),
                    attempt,
                    agent: "sh".to_string(),
                    model: None,
                    worktree: "/wt/T1".to_string(),
                    branch: "feature/t1".to_string(),
                },
            )
        };
        let exited = |seq: u64| {
            dealt(
                seq,
                EventKind::HandedOff {
                    to_model: None,
                    task: "T1".to_string(),
                    from_agent: "sh".to_string(),
                    to_agent: "sh".to_string(),
                    checkpoint: "c0".to_string(),
                    reason: Some(EXIT_REASON.to_string()),
                },
            )
        };
        let mut events = vec![
            spawned(1, 1),
            exited(2),
            exited(3),
            exited(4),
            dealt(
                5,
                EventKind::Escalated {
                    task: Some("T1".to_string()),
                    body: format!(
                        "sh {}: {EXIT_REASON} 4 times in a row on this attempt: pick up by hand",
                        ParkReason::ExitBudget.marker()
                    ),
                    default_action: "pick the task up by hand".to_string(),
                },
            ),
        ];
        assert_eq!(exit_streak(&events, "T1"), 3);
        assert_eq!(
            parked(&events, "T1"),
            Some((events[4].at_ms, ParkReason::ExitBudget))
        );

        events.push(spawned(6, 2));
        assert_eq!(
            exit_streak(&events, "T1"),
            0,
            "a new attempt starts with a fresh budget"
        );
        assert!(
            parked(&events, "T1").is_none(),
            "a new attempt is a human's no longer"
        );
    }

    /// A hand-off that is not an exit hands the task to a new worker, and a new
    /// worker starts with a fresh budget: a human's hand-off must not leave the
    /// newcomer one exit away from an escalation it never earned. The count is
    /// the log's, so this reads the same before and after a restart.
    #[test]
    fn a_human_hand_off_starts_a_fresh_exit_streak() {
        let dealt = |seq: u64, kind: EventKind| Event {
            seq,
            at_ms: 1_700_000_000_000 + seq,
            actor: Actor::Human,
            kind,
        };
        let spawned = |seq: u64, attempt: u32| {
            dealt(
                seq,
                EventKind::Spawned {
                    task: "T1".to_string(),
                    attempt,
                    agent: "sh".to_string(),
                    model: None,
                    worktree: "/wt/T1".to_string(),
                    branch: "feature/t1".to_string(),
                },
            )
        };
        let handed_off = |seq: u64, reason: &str| {
            dealt(
                seq,
                EventKind::HandedOff {
                    to_model: None,
                    task: "T1".to_string(),
                    from_agent: "sh".to_string(),
                    to_agent: "sh".to_string(),
                    checkpoint: "c0".to_string(),
                    reason: Some(reason.to_string()),
                },
            )
        };
        let budget = 3;

        let mut events = vec![spawned(1, 1)];
        assert_eq!(exit_streak(&events, "T1"), 0, "a fresh spawn has no exits");
        for (n, seq) in (1..=budget as u64).zip(2..) {
            events.push(handed_off(seq, EXIT_REASON));
            assert_eq!(
                exit_streak(&events, "T1"),
                n as usize,
                "each exit is the next one of the streak"
            );
        }

        // A human hands the same attempt to another worker: a full budget again.
        events.push(handed_off(2 + budget as u64, "a human handed it on"));
        assert_eq!(
            exit_streak(&events, "T1"),
            0,
            "a human's hand-off starts a fresh budget"
        );
        events.push(handed_off(3 + budget as u64, EXIT_REASON));
        assert_eq!(
            exit_streak(&events, "T1"),
            1,
            "the new worker's exit is the first of its streak"
        );
        assert!(
            exit_streak(&events, "T1") <= budget,
            "the new worker still has its budget"
        );
    }

    /// A host that cannot list its tabs says nothing about the agent: no tick
    /// may read that as an exit and hand the task to somebody else.
    #[test]
    fn a_transient_mux_error_is_not_a_dead_agent() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh", "pi"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let pane = pane_of_tab(&mux, &scratch, &tab_id(&env));
        mux.set_state(&pane, AgentState::Working);
        let flaky = FlakyMux::new(mux, Fault::ListTabs);

        let mut watcher = Watcher::new(Policy::default());
        let before = events(&ctx).len();
        let t0 = 1_700_000_000_000u64;
        for step in 0..5u64 {
            watcher
                .tick(&flaky, &env, t0 + 10_000 * step)
                .unwrap_or_else(|err| panic!("{err}"));
        }

        let log = events(&ctx);
        let fresh = &log[before..];
        assert!(
            !appended(fresh, |kind| matches!(kind, EventKind::Dry { .. })),
            "a transient mux error marked the agent dry"
        );
        assert!(
            !appended(fresh, |kind| matches!(kind, EventKind::HandedOff { .. })),
            "a transient mux error handed the task off"
        );
        assert!(
            fresh.is_empty(),
            "the failing ticks appended {} events",
            fresh.len()
        );
    }

    /// The dogfood false positive this rule exists for: a worker handed
    /// shprd's own watch code, showing "quota", "429" and "rate limit" in a
    /// diff, was marked dry 47s in while it kept working for twenty minutes.
    #[test]
    fn a_working_worker_reading_quota_text_dries_nothing() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = scratch.env(&ctx, &["sh"]);
        // Three of the phrases `data/harness/pi.toml` ships.
        env.programs[0].spec.dry_patterns = [
            "429 Too Many Requests",
            "rate limit exceeded",
            "usage limit reached",
        ]
        .iter()
        .map(|pattern| (*pattern).to_owned())
        .collect();
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let pane = pane_of_tab(&mux, &scratch, &tab_id(&env));
        mux.set_screen(
            &pane,
            "-let quota = load()?;\n-assert_eq!(status, 429);\n+// a rate limit is retried",
        );
        mux.set_state(&pane, AgentState::Working);

        let mut watcher = Watcher::new(Policy::default());
        let before = events(&ctx).len();
        let t0 = 1_700_000_000_000u64;
        for step in 0..5u64 {
            watcher
                .tick(&mux, &env, t0 + 10_000 * step)
                .unwrap_or_else(|err| panic!("{err}"));
        }

        let log = events(&ctx);
        assert!(
            !appended(&log[before..], |kind| matches!(kind, EventKind::Dry { .. })),
            "content on a working worker's screen dried its program"
        );
    }

    /// The environment of [`dry_sh`]: `sh` with a dry phrase, and `pi` to
    /// take over.
    fn dry_sh_env<'a>(scratch: &'a Scratch, ctx: &'a Ctx) -> SpawnEnv<'a> {
        let mut env = scratch.env(ctx, &["sh", "pi"]);
        env.programs[0].spec.dry_patterns = vec![String::from("usage limit reached")];
        env
    }

    /// Runs `watcher` until `sh` stops on a usage-limit line and goes dry, and
    /// answers the watcher and when that happened.
    fn dry_sh(
        scratch: &Scratch,
        ctx: &Ctx,
        env: &SpawnEnv<'_>,
        mut watcher: Watcher,
    ) -> (Watcher, FakeMux, u64) {
        let mux = mux_with_workspace(scratch);
        seed(&mux, env);
        let pane = pane_of_tab(&mux, scratch, &tab_id(env));
        mux.set_screen(&pane, "step 1\nusage limit reached\n");
        mux.set_state(&pane, AgentState::Idle);
        let t0 = 1_700_000_000_000u64;
        for step in 0..=30u64 {
            let now_ms = t0 + 10_000 * step;
            watcher
                .tick(&mux, env, now_ms)
                .unwrap_or_else(|err| panic!("{err}"));
            let dry = events(ctx)
                .iter()
                .any(|event| matches!(&event.kind, EventKind::Dry { agent, .. } if agent == "sh"));
            if dry {
                return (watcher, mux, now_ms);
            }
        }
        panic!("the agent never went dry");
    }

    /// A29: a due canary that finds the quota still spent keeps the program
    /// dry instead of re-admitting it because the cooldown ended.
    /// A29: a probe that cannot answer holds the program for two more backoffs
    /// before the cooldown alone re-admits it, and a program with no probe is
    /// re-admitted as unprobed.
    #[test]
    fn a_probe_that_cannot_answer_is_not_a_quiet_readmission() {
        use shprd_agents::quota::QuotaState;
        let agent = "claude/a29-test-only";
        assert_eq!(
            canary_word(agent, Some(QuotaState::Unknown)),
            CanaryWord::Spent
        );
        assert_eq!(
            canary_word(agent, Some(QuotaState::Unknown)),
            CanaryWord::Spent
        );
        assert_eq!(
            canary_word(agent, Some(QuotaState::Unknown)),
            CanaryWord::Recovered(CANARY_UNANSWERED_REASON)
        );
        assert_eq!(
            canary_word("pi/a29-test-only", None),
            CanaryWord::Recovered(CANARY_REASON)
        );
        assert_eq!(
            canary_word(agent, Some(QuotaState::Ok)),
            CanaryWord::Recovered(CANARY_PROBED_REASON)
        );
    }

    #[test]
    fn a_spent_canary_keeps_the_program_dry() {
        fn spent(_: &str, _: &Path, _: u64) -> Option<shprd_agents::quota::QuotaState> {
            Some(shprd_agents::quota::QuotaState::Dry)
        }
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let watcher = Watcher::new(Policy::default()).with_canary(spent);
        let env = dry_sh_env(&scratch, &ctx);
        let (mut watcher, mux, dry_at) = dry_sh(&scratch, &ctx, &env, watcher);
        let before = events(&ctx).len();
        watcher
            .tick(&mux, &env, dry_at + 910_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let log = events(&ctx);
        assert!(
            !log[before..]
                .iter()
                .any(|event| matches!(event.kind, EventKind::Available { .. })),
            "a spent canary re-admitted the program"
        );
    }

    /// A hand-off ends the attempt, not the outgoing agent's cooldown: once its
    /// retry time passes, the roster must see it as available again.
    #[test]
    fn a_handed_off_agent_is_available_again_after_its_retry_time() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = dry_sh_env(&scratch, &ctx);
        let (mut watcher, mux, dry_at) =
            dry_sh(&scratch, &ctx, &env, Watcher::new(Policy::default()));

        // The first dry backoff is 900s; a tick past it is the probe.
        let before = events(&ctx).len();
        watcher
            .tick(&mux, &env, dry_at + 910_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let log = events(&ctx);
        let fresh = &log[before..];
        let available: Vec<&EventKind> = fresh
            .iter()
            .map(|event| &event.kind)
            .filter(|kind| matches!(kind, EventKind::Available { .. }))
            .collect();
        assert_eq!(
            available,
            vec![&EventKind::Available {
                agent: "sh".to_string(),
                reason: CANARY_REASON.to_string(),
            }],
            "the handed-off agent stayed dry: {} events",
            fresh.len()
        );
        // Nothing probed the agent, so the record must not claim a reset the
        // provider never gave.
        assert!(!format!("{available:?}").contains("reset time passed"));
    }
    /// The reviewer writes findings and stops: the tick that sees them records
    /// the pass, and a file still being written is left alone.
    #[test]
    fn a_finished_review_is_recorded_by_the_watchdog() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["codex"]);
        awaiting_review_task(&ctx);
        let mut watcher = Watcher::new(Policy::default());
        write_findings(&env, &scratch, "[]", Duration::from_millis(50));

        let (lines, fresh) = tick_events(&mut watcher, &ctx, &env, 1_700_000_000_000);
        assert!(
            !appended(&fresh, |kind| matches!(kind, EventKind::GatePassed { .. })),
            "a findings file a moment old was read: {lines:?}"
        );

        write_findings(&env, &scratch, "[]", Duration::from_secs(10));
        let (lines, fresh) = tick_events(&mut watcher, &ctx, &env, 1_700_000_010_000);
        assert!(
            appended(&fresh, |kind| matches!(
                kind,
                EventKind::GatePassed { gate, attempt, .. }
                    if gate == REVIEW_GATE && *attempt == 1
            )),
            "no review gate result was recorded: {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line == "\u{25c7} T1 review passed"),
            "{lines:?}"
        );
        // The watch records the verdict as the engine, whoever started it: the
        // context here is a human's, and only the engine may record a review.
        let verdict = fresh
            .iter()
            .find(|event| {
                matches!(&event.kind, EventKind::GatePassed { gate, .. } if gate == REVIEW_GATE)
            })
            .unwrap_or_else(|| panic!("no verdict to inspect: {lines:?}"));
        assert_eq!(verdict.actor, Actor::Engine, "the verdict's actor");
        assert!(
            matches!(
                &verdict.kind,
                EventKind::GatePassed { source: Some(source), .. }
                    if !source.reviewer.is_empty() && !source.findings_sha256.is_empty()
            ),
            "the verdict carried no provenance: {:?}",
            verdict.kind
        );
    }

    /// A review another decider already recorded is not recorded again.
    ///
    /// The race the M9 gate's reviewer found: the service's own pass and a
    /// `shprd watch` both fold the log while a review is owed, and only the log
    /// under its lock can tell the second of them that the first recorded the
    /// verdict. The state handed in here is the one a watchdog already read, so
    /// the competing verdict lands in exactly that window.
    #[test]
    fn a_review_the_service_already_decided_is_left_alone() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["codex"]);
        awaiting_review_task(&ctx);
        write_findings(&env, &scratch, "[]", Duration::from_secs(10));
        // What this pass planned from: the review is still owed.
        let planned = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        let request = planned
            .tasks
            .get("T1")
            .and_then(|task| task.attempts.last())
            .and_then(|attempt| attempt.reviews.last())
            .map(|request| (request.reviewer.clone(), request.seq))
            .unwrap_or_else(|| panic!("the fixture requested no review"));
        // What the service's pass recorded in the meantime, reading the same
        // settled packet from its own state.
        ctx.as_actor(Actor::Engine)
            .commit(EventKind::GatePassed {
                task: "T1".to_string(),
                attempt: 1,
                gate: REVIEW_GATE.to_string(),
                findings: Vec::new(),
                source: Some(shprd_core::event::ReviewSource {
                    reviewer: request.0,
                    findings_sha256: shprd_core::hash::sha256_hex(b"[]"),
                    request_seq: request.1,
                }),
            })
            .unwrap_or_else(|err| panic!("{err}"));
        let before = events(&ctx).len();

        let mut watcher = Watcher::new(Policy::default());
        let mut lines = Vec::new();
        watcher.tick_reviews(&FakeMux::default(), &env, &planned, true, &mut lines);

        let fresh = &events(&ctx)[before..];
        assert!(
            !appended(fresh, |kind| matches!(
                kind,
                EventKind::GatePassed { .. } | EventKind::GateFailed { .. }
            )),
            "the decision was recorded twice: {lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("review p")),
            "a review this pass did not decide is not reported as its own: {lines:?}"
        );
    }

    /// The reviewer's tab, recorded the way `shprd agent review` records it.
    fn reviewer_tab(scratch: &Scratch, env: &SpawnEnv<'_>) -> (FakeMux, PaneId) {
        let mux = mux_with_workspace(scratch);
        let space = mux
            .find_space(&spawn::repo_space_name(&scratch.repo_name()))
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("no space"));
        let tab = mux.with_pane(&space.id, "reviewer");
        let record = review::tab_record_path(&env.briefs_dir, &env.run, "T1", 1);
        std::fs::create_dir_all(record.parent().unwrap_or(&env.briefs_dir))
            .unwrap_or_else(|err| panic!("{err}"));
        std::fs::write(&record, tab.id.as_str()).unwrap_or_else(|err| panic!("{err}"));
        (mux, tab.root_pane)
    }

    /// A malformed file is first sent back to the reviewer; the rewrite it
    /// answers with is read and its verdict recorded, with no escalation.
    #[test]
    fn malformed_then_valid_findings_record_a_verdict() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["codex"]);
        awaiting_review_task(&ctx);
        let (mux, pane) = reviewer_tab(&scratch, &env);
        write_findings(&env, &scratch, "[] trailing", Duration::from_secs(10));

        let mut watcher = Watcher::new(Policy::default());
        let before = events(&ctx).len();
        let lines = watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(
            !appended(&events(&ctx)[before..], is_escalation),
            "the reviewer is asked first: {lines:?}"
        );
        let sent = prompts(&mux);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, pane);
        assert!(sent[0].1.contains("Rewrite"), "{}", sent[0].1);

        // Still waiting, so nothing more is said.
        watcher
            .tick(&mux, &env, 1_700_000_010_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(prompts(&mux).len(), 1, "asked once");
        assert!(!appended(&events(&ctx)[before..], is_escalation));

        write_findings(&env, &scratch, "[]", Duration::from_secs(10));
        let lines = watcher
            .tick(&mux, &env, 1_700_000_020_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(
            appended(&events(&ctx)[before..], |kind| matches!(
                kind,
                EventKind::GatePassed { gate, .. } if gate == REVIEW_GATE
            )),
            "no verdict: {lines:?}"
        );
    }

    /// A reviewer that rewrites the file and still gets it wrong is escalated.
    #[test]
    fn a_rewrite_that_is_still_malformed_is_escalated() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["codex"]);
        awaiting_review_task(&ctx);
        let (mux, _) = reviewer_tab(&scratch, &env);
        write_findings(&env, &scratch, "nope", Duration::from_secs(20));
        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let before = events(&ctx).len();
        write_findings(&env, &scratch, "still nope", Duration::from_secs(10));
        watcher
            .tick(&mux, &env, 1_700_000_010_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(appended(&events(&ctx)[before..], is_escalation));
    }

    /// An attempt whose first review was escalated for unreadable findings is
    /// reviewed again, and the new review's valid findings are recorded.
    #[test]
    fn an_escalated_attempt_reviewed_again_gets_its_verdict() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["codex"]);
        awaiting_review_task(&ctx);
        write_findings(&env, &scratch, "not json", Duration::from_secs(10));
        let mut watcher = Watcher::new(Policy::default());
        let (first, _) = tick_events(&mut watcher, &ctx, &env, 1_700_000_000_000);
        assert!(first.iter().any(|l| l.contains("invalid")), "{first:?}");

        // `review --again`: a second request, and the file removed then rewritten.
        ctx.commit(EventKind::ReviewRequested {
            task: "T1".to_string(),
            attempt: 1,
            reviewer: "codex".to_string(),
            degraded: false,
            note: None,
            head: None,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        write_findings(&env, &scratch, "[]", Duration::from_secs(10));
        let (lines, fresh) = tick_events(&mut watcher, &ctx, &env, 1_700_000_100_000);
        assert!(
            appended(&fresh, |kind| matches!(
                kind,
                EventKind::GatePassed { gate, .. } if gate == REVIEW_GATE
            )),
            "the second review was never read: {lines:?}"
        );
    }

    /// A reviewer whose tab vanishes without findings raises one card, with the
    /// last lines it showed; a live reviewer raises none.
    #[test]
    fn a_reviewer_that_ends_without_findings_raises_one_crash_card() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["codex"]);
        awaiting_review_task(&ctx);
        let mux = mux_with_workspace(&scratch);
        let space = mux
            .find_space(&spawn::repo_space_name(&scratch.repo_name()))
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("no space"));
        let tab = mux.with_pane(&space.id, "reviewer");
        mux.set_screen(&tab.root_pane, "dyld: Library not loaded: libfoo");
        let record = review::tab_record_path(&env.briefs_dir, &env.run, "T1", 1);
        std::fs::create_dir_all(record.parent().unwrap_or(&env.briefs_dir))
            .unwrap_or_else(|err| panic!("{err}"));
        std::fs::write(&record, tab.id.as_str()).unwrap_or_else(|err| panic!("{err}"));

        let tick_on = |mux: &FakeMux, watcher: &mut Watcher, ctx: &Ctx, env: &SpawnEnv<'_>, now| {
            let before = events(ctx).len();
            let lines = watcher
                .tick(mux, env, now)
                .unwrap_or_else(|err| panic!("{err}"));
            (lines, events(ctx)[before..].to_vec())
        };
        let mut watcher = Watcher::new(Policy::default());
        let (_, fresh) = tick_on(&mux, &mut watcher, &ctx, &env, 1_000);
        assert!(
            !appended(&fresh, is_escalation),
            "a live reviewer is not a crash"
        );

        mux.close_tab(&tab.id).unwrap_or_else(|err| panic!("{err}"));
        let (lines, fresh) = tick_on(&mux, &mut watcher, &ctx, &env, 2_000);
        let body = fresh
            .iter()
            .find_map(|event| match &event.kind {
                EventKind::Escalated { body, .. } => Some(body.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no crash card: {lines:?}"));
        assert!(body.contains("reviewer crashed"), "{body}");
        assert!(body.contains("retry?"), "{body}");
        assert!(body.contains("Library not loaded"), "{body}");

        let (_, again) = tick_on(&mux, &mut watcher, &ctx, &env, 3_000);
        assert!(!appended(&again, is_escalation), "one card per crash");
    }

    /// A reviewer the host has not listed yet (a slow start) is not a crash:
    /// no card while it is missing inside the grace, none once it shows up and
    /// writes its findings, and one with its last output when it is lost after
    /// having been seen alive (the test above).
    #[test]
    fn a_slow_starting_reviewer_is_not_reported_crashed() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["codex"]);
        awaiting_review_task(&ctx);
        let mux = mux_with_workspace(&scratch);
        let record = review::tab_record_path(&env.briefs_dir, &env.run, "T1", 1);
        std::fs::create_dir_all(record.parent().unwrap_or(&env.briefs_dir))
            .unwrap_or_else(|err| panic!("{err}"));
        // The record names a tab the host does not list yet.
        std::fs::write(&record, "slow-tab").unwrap_or_else(|err| panic!("{err}"));

        let mut watcher = Watcher::new(Policy::default());
        let before = events(&ctx).len();
        for now in [1_000, 2_000, 3_000] {
            watcher
                .tick(&mux, &env, now)
                .unwrap_or_else(|err| panic!("{err}"));
        }
        assert!(
            !appended(&events(&ctx)[before..], is_escalation),
            "a tab not listed yet is not a crash"
        );

        // With the grace spent and the tab still missing, it is one.
        let mut watcher =
            Watcher::new(Policy::default()).with_unseen_grace(std::time::Duration::ZERO);
        let lines = watcher
            .tick(&mux, &env, 4_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(
            appended(&events(&ctx)[before..], is_escalation),
            "a tab missing past the grace is a crash: {lines:?}"
        );
    }

    /// A blocking finding fails the gate, and the line says so.
    #[test]
    fn a_failing_review_is_recorded_as_a_failed_gate() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["codex"]);
        awaiting_review_task(&ctx);
        let findings = r#"[{"severity":"critical","title":"wrong","location":null,
            "detail":"it does not do what the contract asks"}]"#;
        write_findings(&env, &scratch, findings, Duration::from_secs(10));

        let mut watcher = Watcher::new(Policy::default());
        let (lines, fresh) = tick_events(&mut watcher, &ctx, &env, 1_700_000_000_000);
        assert!(
            appended(&fresh, |kind| matches!(
                kind,
                EventKind::GateFailed { gate, .. } if gate == REVIEW_GATE
            )),
            "no failed review gate was recorded: {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line == "\u{25c7} T1 review failed"),
            "{lines:?}"
        );
    }

    /// An unreadable file is one escalation, not one per tick.
    ///
    /// The body begins with [`shprd_core::review::invalid_findings_prefix`], which
    /// is also what the service's own pass compares, so `watch` and `serve`
    /// cannot each escalate the same file.
    #[test]
    fn an_invalid_findings_file_is_escalated_once() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["codex"]);
        awaiting_review_task(&ctx);
        write_findings(&env, &scratch, "not json", Duration::from_secs(10));

        let mut watcher = Watcher::new(Policy::default());
        let (first, fresh) = tick_events(&mut watcher, &ctx, &env, 1_700_000_000_000);
        assert!(
            appended(&fresh, |kind| matches!(
                kind,
                EventKind::Escalated { task, body, .. }
                    if task.as_deref() == Some("T1")
                        && body.contains(shprd_core::review::invalid_findings_prefix("T1").as_str())
            )),
            "an invalid file was not escalated: {first:?}"
        );
        let (_, fresh) = tick_events(&mut watcher, &ctx, &env, 1_700_000_010_000);
        assert!(
            !appended(&fresh, |kind| matches!(kind, EventKind::Escalated { .. })),
            "the same invalid file was escalated twice"
        );
        assert!(
            !appended(&fresh, |kind| matches!(
                kind,
                EventKind::GatePassed { .. } | EventKind::GateFailed { .. }
            )),
            "an invalid file decided a review"
        );
    }

    /// The orchestrator a launcher started, recorded in `mux` and the log.
    ///
    /// The pane is a real tab in the fake host, because a prompt to a pane the
    /// host has never heard of fails.
    fn record_orchestrator(mux: &FakeMux, ctx: &Ctx, scratch: &Scratch) -> PaneId {
        let name = spawn::repo_space_name(&scratch.repo_name());
        let workspace = mux
            .find_space(&name)
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("no workspace"));
        let tab = mux
            .spawn(&workspace.id, "orchestrator", &[], &[], scratch.root())
            .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::OrchestratorLaunched {
            title: tab.title.clone(),
            pane: tab.root_pane.as_str().to_string(),
            process_group: 1,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        tab.root_pane
    }

    /// The prompts the fake host was asked to type, in order.
    fn prompts(mux: &FakeMux) -> Vec<(PaneId, String)> {
        mux.calls()
            .into_iter()
            .filter_map(|call| match call {
                shprd_mux::fake::Call::Write(pane, text, _) => Some((pane, text)),
                _ => None,
            })
            .collect()
    }

    /// Commits `T1`'s spawn and a completed report: the state a review is due
    /// for, and the one the orchestrator has to be told about.
    fn reported(ctx: &Ctx) {
        ctx.commit(EventKind::Spawned {
            task: "T1".to_string(),
            attempt: 1,
            agent: "codex".to_string(),
            model: None,
            worktree: "/tmp/wt".to_string(),
            branch: "feature/x".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::Reported {
            task: "T1".to_string(),
            attempt: 1,
            status: ReportStatus::Completed,
            summary: "did it".to_string(),
            tests: Vec::new(),
            checks: vec![shprd_core::event::CheckReport::passed(
                "tests",
                "cargo test",
            )],
            changed_paths: Vec::new(),
            commit: None,
            skills_used: Vec::new(),
            proofs: Vec::new(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        // A hand-in is routine; the news a coordinator must act on is the ask.
        ctx.commit(EventKind::Escalated {
            task: Some("T1".to_string()),
            body: "the review did not start".to_string(),
            default_action: "retry".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
    }

    /// Adds a second task `T2` to the plan.
    fn task_t2(ctx: &Ctx) {
        ctx.commit(EventKind::TaskAdded {
            task: "T2".to_string(),
            title: "Second task".to_string(),
            scope: vec!["crates/shprd-core".to_string()],
            acceptance: vec!["it folds".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
    }

    /// An event about nothing in particular, at `seq`.
    fn ev(seq: u64, kind: EventKind) -> Event {
        Event {
            seq,
            at_ms: seq * 1000,
            actor: Actor::Engine,
            kind,
        }
    }

    /// A reported task reaches the orchestrator as one prompt naming the review.
    #[test]
    fn a_reported_task_wakes_the_orchestrator() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        let pane = record_orchestrator(&mux, &ctx, &scratch);
        reported(&ctx);

        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));

        let sent = prompts(&mux);
        assert_eq!(sent.len(), 1, "one prompt, not one per tick: {sent:?}");
        assert_eq!(
            sent[0].0, pane,
            "the prompt goes to the orchestrator's pane"
        );
        assert!(
            sent[0].1.starts_with("[from shprd] "),
            "marked as shprd's, so the chat draws a news line and not the person's \
             bubble: {}",
            sent[0].1
        );
        assert!(
            sent[0]
                .1
                .contains("ask the human: the review did not start"),
            "{}",
            sent[0].1
        );
        assert!(
            ctx.state()
                .unwrap_or_else(|err| panic!("{err}"))
                .notified_up_to_seq
                .is_some(),
            "delivery is recorded, or a restart would say it all again"
        );
    }

    /// The wall clock now, in ms, so a hand-in the real log stamped is past its grace.
    fn wall_ms() -> u64 {
        u64::try_from(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|since| since.as_millis())
                .unwrap_or(0),
        )
        .unwrap_or(0)
    }

    /// Commits a completed hand-in for `T1` attempt `attempt`, nothing after it.
    fn hand_in(ctx: &Ctx, attempt: u32) {
        ctx.commit(EventKind::Spawned {
            task: "T1".to_string(),
            attempt,
            agent: "codex".to_string(),
            model: None,
            worktree: "/tmp/wt".to_string(),
            branch: "feature/x".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::Reported {
            task: "T1".to_string(),
            attempt,
            status: ReportStatus::Completed,
            summary: "did it".to_string(),
            tests: Vec::new(),
            checks: vec![shprd_core::event::CheckReport::passed(
                "tests",
                "cargo test",
            )],
            changed_paths: Vec::new(),
            commit: None,
            skills_used: Vec::new(),
            proofs: Vec::new(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
    }

    /// A hand-in whose review never started is told to the coordinator, once it
    /// has waited past the grace; a fresh one, or one whose review was requested,
    /// is routine and stays off the chat.
    #[test]
    fn a_hand_in_whose_review_did_not_start_wakes_the_orchestrator() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        record_orchestrator(&mux, &ctx, &scratch);
        hand_in(&ctx, 1);

        let mut watcher = Watcher::new(Policy::default());
        let fresh = wall_ms();
        watcher
            .tick(&mux, &env, fresh)
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(
            prompts(&mux).is_empty(),
            "a hand-in the tick is about to review is routine: {:?}",
            prompts(&mux)
        );

        watcher
            .tick(&mux, &env, fresh + REVIEW_START_GRACE_MS + 1_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let sent = prompts(&mux);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(
            sent[0]
                .1
                .contains("[T1] handed in, but its review has not started"),
            "{}",
            sent[0].1
        );
    }

    /// A review requested for the hand-in is the review starting: no notice.
    #[test]
    fn a_hand_in_with_its_review_requested_stays_quiet() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        record_orchestrator(&mux, &ctx, &scratch);
        hand_in(&ctx, 1);
        ctx.commit(EventKind::ReviewRequested {
            task: "T1".to_string(),
            attempt: 1,
            reviewer: "claude".to_string(),
            degraded: false,
            note: None,
            head: None,
        })
        .unwrap_or_else(|err| panic!("{err}"));

        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, wall_ms() + REVIEW_START_GRACE_MS + 1_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(prompts(&mux).is_empty(), "{:?}", prompts(&mux));
    }

    /// A review requested for an earlier attempt does not hide a later hand-in
    /// whose own review never started.
    #[test]
    fn an_earlier_attempts_review_does_not_hide_a_later_hand_in() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        record_orchestrator(&mux, &ctx, &scratch);
        hand_in(&ctx, 1);
        ctx.commit(EventKind::ReviewRequested {
            task: "T1".to_string(),
            attempt: 1,
            reviewer: "claude".to_string(),
            degraded: false,
            note: None,
            head: None,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::GateFailed {
            task: "T1".to_string(),
            attempt: 1,
            gate: "tests".to_string(),
            findings: Vec::new(),
            source: None,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        hand_in(&ctx, 2);

        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, wall_ms() + REVIEW_START_GRACE_MS + 1_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let sent = prompts(&mux);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(
            sent[0].1.contains("review has not started"),
            "{}",
            sent[0].1
        );
    }

    /// Hands in `attempt` of T1 and fails its review with one finding titled
    /// `title`, then runs one watcher tick and returns the prompts it sent.
    fn fail_review_and_tick(
        watcher: &mut Watcher,
        mux: &FakeMux,
        env: &SpawnEnv<'_>,
        ctx: &Ctx,
        attempt: u32,
        title: &str,
    ) -> Vec<String> {
        hand_in(ctx, attempt);
        let request = ctx
            .as_actor(Actor::Engine)
            .commit(EventKind::ReviewRequested {
                task: "T1".to_string(),
                attempt,
                reviewer: "claude".to_string(),
                degraded: false,
                note: None,
                head: None,
            })
            .unwrap_or_else(|err| panic!("{err}"));
        ctx.as_actor(Actor::Engine)
            .commit(EventKind::GateFailed {
                task: "T1".to_string(),
                attempt,
                gate: REVIEW_GATE.to_string(),
                findings: vec![shprd_core::event::Finding {
                    severity: shprd_core::event::Severity::Major,
                    title: title.to_string(),
                    location: None,
                    detail: "fix it".to_string(),
                }],
                source: Some(shprd_core::event::ReviewSource {
                    reviewer: "claude".to_string(),
                    findings_sha256: shprd_core::hash::sha256_hex(b"[]"),
                    request_seq: request.seq,
                }),
            })
            .unwrap_or_else(|err| panic!("{err}"));
        let before = prompts(mux).len();
        watcher
            .tick(mux, env, 1_700_000_000_000 + u64::from(attempt))
            .unwrap_or_else(|err| panic!("{err}"));
        prompts(mux)
            .into_iter()
            .skip(before)
            .map(|(_, text)| text)
            .collect()
    }

    /// A review failing with a new finding each round is the tick's to send
    /// back, round after round; the coordinator is told only once the round
    /// count is reached.
    #[test]
    fn a_review_reaching_the_round_count_wakes_the_orchestrator() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        record_orchestrator(&mux, &ctx, &scratch);
        let rounds = env.settings.resolve(None).tasks().review_rounds;
        assert!(rounds >= 4, "the default allows at least 4 rounds");
        let mut watcher = Watcher::new(Policy::default());
        for attempt in 1..=rounds {
            let sent = fail_review_and_tick(
                &mut watcher,
                &mux,
                &env,
                &ctx,
                attempt,
                &format!("wrong {attempt}"),
            );
            if attempt < rounds {
                assert!(sent.is_empty(), "round {attempt} is the tick's: {sent:?}");
            } else {
                assert_eq!(sent.len(), 1, "{sent:?}");
                assert!(sent[0].contains("[T1] review stalled"), "{}", sent[0]);
                assert!(sent[0].contains("wrong "), "findings ride along");
                assert!(sent[0].contains("no round is left"), "{}", sent[0]);
                assert!(sent[0].contains("review-out-"), "choices ride along");
            }
        }
    }

    /// The same finding in two rounds in a row tells the coordinator at once.
    #[test]
    fn a_finding_that_comes_back_wakes_the_orchestrator() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        record_orchestrator(&mux, &ctx, &scratch);
        let mut watcher = Watcher::new(Policy::default());
        let first = fail_review_and_tick(&mut watcher, &mux, &env, &ctx, 1, "Missing test");
        assert!(first.is_empty(), "{first:?}");
        let second = fail_review_and_tick(&mut watcher, &mux, &env, &ctx, 2, "missing test");
        assert_eq!(second.len(), 1, "{second:?}");
        assert!(second[0].contains("[T1] review stalled"), "{}", second[0]);
        assert!(
            second[0].contains("same finding came back"),
            "{}",
            second[0]
        );
    }

    /// Every choice the stalled-review notice offers is accepted at runtime, and
    /// the two it used to offer that a failed task refuses are gone.
    #[test]
    fn a_stalled_review_offers_only_choices_that_work() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        record_orchestrator(&mux, &ctx, &scratch);
        let rounds = env.settings.resolve(None).tasks().review_rounds;
        let mut watcher = Watcher::new(Policy::default());
        fail_review_and_tick(&mut watcher, &mux, &env, &ctx, 1, "Missing test");
        let second = fail_review_and_tick(&mut watcher, &mux, &env, &ctx, 2, "missing test");
        assert_eq!(second.len(), 1, "{second:?}");
        let text = &second[0];
        // It says why, with the rounds left, and never that none is left.
        assert!(
            text.contains(&format!(
                "the same finding came back, with {} round(s) left",
                rounds - 2
            )),
            "{text}"
        );
        assert!(!text.contains("no round is left"), "{text}");
        // The retired wording and the choices that do not work are gone.
        assert!(!text.contains("ask the human"), "{text}");
        assert!(!text.contains("Accept anyway"), "{text}");
        assert!(!text.contains("agent handoff"), "{text}");
        assert!(text.contains("settle it yourself"), "{text}");
        let card = shprd_core::gate::rounds_spent_ask(2);
        assert!(text.contains(&format!("`{card}`")), "{text}");
        assert!(text.contains(shprd_core::gate::RETRY_CHOICE), "{text}");

        // Choice 1: the card's retry answer is a granted round.
        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        let task = state.tasks.get("T1").unwrap_or_else(|| panic!("no T1"));
        assert!(
            shprd_core::gate::spent_options(task)
                .iter()
                .any(|option| option == shprd_core::gate::RETRY_CHOICE)
        );
        assert!(shprd_core::gate::wants_another_round(
            shprd_core::gate::RETRY_CHOICE
        ));
        // Choice 2: proposing the drop raises its card on the failed task.
        assert!(text.contains("agent propose drop T1"), "{text}");
        crate::cmd::propose::propose_verb(
            &ctx,
            &crate::cli::ProposeArgs {
                verb: crate::cli::ProposedVerb::Drop,
                task: "T1".to_string(),
                reason: "shprd test".to_string(),
                rule: None,
                agent: None,
            },
        )
        .unwrap_or_else(|err| panic!("the drop proposal was refused: {err:?}"));
    }

    /// A stalled review's escalation (the card the verdict raises) reaches the
    /// coordinator as the same settle-it-yourself notice, not "ask the human".
    #[test]
    fn a_stall_escalation_is_settled_by_the_coordinator() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        record_orchestrator(&mux, &ctx, &scratch);
        let mut watcher = Watcher::new(Policy::default());
        fail_review_and_tick(&mut watcher, &mux, &env, &ctx, 1, "Missing test");
        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        let task = state.tasks.get("T1").unwrap_or_else(|| panic!("no T1"));
        let body = shprd_core::gate::rounds_spent_body(task, 1, 1, 1);
        assert!(body.contains("no round is left"), "{body}");
        ctx.commit(EventKind::Escalated {
            task: Some("T1".to_string()),
            body,
            default_action: shprd_core::gate::ESCALATION_ACTION.to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let before = prompts(&mux).len();
        watcher
            .tick(&mux, &env, 1_700_000_100_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let sent: Vec<String> = prompts(&mux)
            .into_iter()
            .skip(before)
            .map(|(_, text)| text)
            .collect();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].contains("settle it yourself"), "{}", sent[0]);
        assert!(!sent[0].contains("ask the human"), "{}", sent[0]);
        assert!(!sent[0].contains("agent handoff"), "{}", sent[0]);
    }

    /// Two things to act on in one tick are one prompt, not two.
    #[test]
    fn two_notices_in_one_tick_are_one_prompt() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        record_orchestrator(&mux, &ctx, &scratch);
        reported(&ctx);
        task_t2(&ctx);
        ctx.commit(EventKind::Escalated {
            task: Some("T2".to_string()),
            body: "the reviewer's model is gone".to_string(),
            default_action: "retry with another reviewer".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));

        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));

        let sent = prompts(&mux);
        assert_eq!(sent.len(), 1, "one turn of input: {sent:?}");
        assert!(
            sent[0]
                .1
                .contains("[T1] ask the human: the review did not start")
        );
        assert!(
            sent[0]
                .1
                .contains("[T2] ask the human: the reviewer's model is gone"),
            "{}",
            sent[0].1
        );
    }

    /// A restarted watchdog reads the watermark and says nothing twice.
    #[test]
    fn a_restart_replays_no_notice() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        record_orchestrator(&mux, &ctx, &scratch);
        reported(&ctx);
        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(prompts(&mux).len(), 1, "the first pass told it once");
        mux.take_calls();

        // A new process: no memory but the log's, and the log says it knows.
        let mut restarted = Watcher::new(Policy::default());
        restarted
            .tick(&mux, &env, 1_700_000_030_000)
            .unwrap_or_else(|err| panic!("{err}"));

        assert!(
            prompts(&mux).is_empty(),
            "an old notice was replayed: {:?}",
            prompts(&mux)
        );
    }

    /// A first run on a log full of history tells only what is true now.
    #[test]
    fn a_first_run_does_not_replay_thirteen_thousand_escalations() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        record_orchestrator(&mux, &ctx, &scratch);
        // A run that lived: one task waiting for a review, another escalated
        // thousands of times over its life. Written straight to the log, so the
        // fixture is the log and not a hundred thousand folds.
        let mut log: Vec<Event> = events(&ctx);
        let base = log.len() as u64;
        log.push(ev(
            base + 1,
            EventKind::Spawned {
                task: "T1".to_string(),
                attempt: 1,
                agent: "codex".to_string(),
                model: None,
                worktree: "/tmp/wt".to_string(),
                branch: "feature/x".to_string(),
            },
        ));
        log.push(ev(
            base + 2,
            EventKind::Reported {
                task: "T1".to_string(),
                attempt: 1,
                status: ReportStatus::Completed,
                summary: "did it".to_string(),
                tests: Vec::new(),
                checks: vec![shprd_core::event::CheckReport::passed(
                    "tests",
                    "cargo test",
                )],
                changed_paths: Vec::new(),
                commit: None,
                skills_used: Vec::new(),
                proofs: Vec::new(),
            },
        ));
        log.push(ev(
            base + 3,
            EventKind::TaskAdded {
                task: "T2".to_string(),
                title: "Second task".to_string(),
                scope: vec!["crates/shprd-core".to_string()],
                acceptance: vec!["it folds".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
        ));
        log.push(ev(
            base + 4,
            EventKind::Escalated {
                task: Some("T1".to_string()),
                body: "the review did not start".to_string(),
                default_action: "retry".to_string(),
            },
        ));
        let oldest = base + 5;
        for n in 0..13_000u64 {
            log.push(ev(
                oldest + n,
                EventKind::Escalated {
                    task: Some("T2".to_string()),
                    body: format!("the same stall, seen again ({n})"),
                    default_action: "retry".to_string(),
                },
            ));
        }
        let text: String = log
            .iter()
            .map(|event| serde_json::to_string(event).unwrap_or_else(|err| panic!("{err}")) + "\n")
            .collect();
        std::fs::write(&ctx.log_path, text).unwrap_or_else(|err| panic!("{err}"));

        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));

        let sent = prompts(&mux);
        assert_eq!(sent.len(), 1, "one prompt: {sent:?}");
        let text = &sent[0].1;
        assert!(
            text.contains("ask the human: the review did not start"),
            "the current state was not told: {text}"
        );
        assert!(
            text.contains("the same stall, seen again (12999)"),
            "the newest escalation is the one that still stands: {text}"
        );
        assert!(
            text.lines().count() <= 3,
            "the history was replayed: {} lines",
            text.lines().count()
        );
    }

    /// A run with no coordinator at all is the default service setup, not a
    /// fault: its notices are kept for a later pass and nothing is printed at a
    /// person who is not there to read it.
    #[test]
    fn a_run_with_no_coordinator_says_nothing_about_it() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        reported(&ctx);

        let mut watcher = Watcher::new(Policy::default());
        let lines = watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));

        assert!(
            !lines
                .iter()
                .any(|line| line.contains("no orchestrator pane is recorded")),
            "the default run prints no complaint about having no coordinator: {lines:?}"
        );
        assert!(prompts(&mux).is_empty(), "there is nobody to type at");
        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            state.notified_up_to_seq, None,
            "the notice is kept for a coordinator added later"
        );
    }

    /// A refused prompt keeps the tick green and the watermark where it was.
    #[test]
    fn a_failed_prompt_does_not_lose_the_notice() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        // A pane the host has never heard of: the prompt cannot land.
        ctx.commit(EventKind::OrchestratorLaunched {
            title: "orchestrator".to_string(),
            pane: "gone:pane".to_string(),
            process_group: 1,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        reported(&ctx);

        let mut watcher = Watcher::new(Policy::default());
        let lines = watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("a lost prompt must not fail the tick: {err}"));

        assert!(
            lines
                .iter()
                .any(|line| line.contains("ask the human: the review did not start")),
            "the notice was neither delivered nor printed: {lines:?}"
        );
        let state = ctx.state().unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            state.notified_up_to_seq, None,
            "a notice that never landed must not be marked as delivered"
        );
    }

    /// A notice is never typed into an orchestrator waiting on its own prompt:
    /// the next line in that pane is that prompt's answer, not a notice.
    #[test]
    fn a_blocked_orchestrator_is_not_typed_at() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        let pane = record_orchestrator(&mux, &ctx, &scratch);
        reported(&ctx);
        // A screen the host hands over with no prompt on it, and a state of its
        // own: the state is the signal here, not the readable screen.
        mux.set_screen(&pane, "thinking…\n> ");
        mux.set_state(&pane, AgentState::Blocked);

        let mut watcher = Watcher::new(Policy::default());
        let at = 1_700_000_000_000;
        let lines = watcher
            .tick(&mux, &env, at)
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(
            prompts(&mux).is_empty(),
            "the notice was typed into a prompt: {:?}",
            prompts(&mux)
        );
        assert_eq!(
            ctx.state()
                .unwrap_or_else(|err| panic!("{err}"))
                .notified_up_to_seq,
            None,
            "a notice that was not delivered must not be marked as delivered"
        );
        assert!(lines.is_empty(), "nothing to say yet: {lines:?}");

        // The human answered, so the next tick delivers what waited.
        mux.set_state(&pane, AgentState::Idle);
        watcher
            .tick(&mux, &env, at + 5_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(prompts(&mux).len(), 1, "{:?}", prompts(&mux));
        assert!(
            ctx.state()
                .unwrap_or_else(|err| panic!("{err}"))
                .notified_up_to_seq
                .is_some(),
            "the delivered notice is recorded"
        );
    }

    /// A host that reports no state still shows the prompt on its screen.
    #[test]
    fn a_trust_prompt_on_screen_is_not_typed_at() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = scratch.env(&ctx, &["sh"]);
        env.programs.push(Program {
            spec: trust_spec("claude"),
            installed: true,
        });
        let mux = mux_with_workspace(&scratch);
        let pane = record_orchestrator(&mux, &ctx, &scratch);
        reported(&ctx);
        mux.set_screen(
            &pane,
            "Do you trust the files in this folder?\nIs this a project you created or one you trust?",
        );

        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));

        assert!(
            prompts(&mux).is_empty(),
            "the notice answered the trust prompt: {:?}",
            prompts(&mux)
        );
        assert_eq!(
            ctx.state()
                .unwrap_or_else(|err| panic!("{err}"))
                .notified_up_to_seq,
            None
        );
    }

    /// A readable screen with no prompt on it is a working orchestrator, so the
    /// notice is typed and recorded: only a matched pattern may hold it back.
    #[test]
    fn a_plain_screen_does_not_hold_the_notice_back() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = scratch.env(&ctx, &["sh"]);
        env.programs.push(Program {
            spec: trust_spec("claude"),
            installed: true,
        });
        let mux = mux_with_workspace(&scratch);
        let pane = record_orchestrator(&mux, &ctx, &scratch);
        reported(&ctx);
        mux.set_screen(&pane, "working on it\n> 3 tasks queued\n");

        let mut watcher = Watcher::new(Policy::default());
        let lines = watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));

        assert_eq!(prompts(&mux).len(), 1, "nothing was typed: {lines:?}");
        assert!(
            prompts(&mux)[0]
                .1
                .contains("ask the human: the review did not start"),
            "the wrong line was typed: {:?}",
            prompts(&mux)
        );
        assert!(
            ctx.state()
                .unwrap_or_else(|err| panic!("{err}"))
                .notified_up_to_seq
                .is_some(),
            "a notice that landed must be recorded, or it is sent again"
        );
    }

    /// A screen the host will not hand over says nothing about a prompt, so it
    /// is no more a reason to hold a notice back than an unknown state is.
    #[test]
    fn an_unreadable_screen_does_not_hold_the_notice_back() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = scratch.env(&ctx, &["sh"]);
        env.programs.push(Program {
            spec: trust_spec("claude"),
            installed: true,
        });
        let mux = mux_with_workspace(&scratch);
        let pane = record_orchestrator(&mux, &ctx, &scratch);
        reported(&ctx);
        mux.failing_read_of(&pane, "the screen could not be read");

        let mut watcher = Watcher::new(Policy::default());
        let lines = watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));

        assert_eq!(prompts(&mux).len(), 1, "nothing was typed: {lines:?}");
        assert!(
            ctx.state()
                .unwrap_or_else(|err| panic!("{err}"))
                .notified_up_to_seq
                .is_some(),
            "a notice that landed must be recorded, or it is sent again"
        );
    }

    /// A wait past the threshold is one line and one escalation, not one a tick.
    #[test]
    fn a_long_blocked_orchestrator_is_escalated_once() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        let pane = record_orchestrator(&mux, &ctx, &scratch);
        reported(&ctx);
        mux.set_screen(&pane, "thinking…\n> ");
        mux.set_state(&pane, AgentState::Blocked);

        let mut watcher = Watcher::new(Policy::default());
        let at = 1_700_000_000_000;
        let early = watcher
            .tick(&mux, &env, at)
            .unwrap_or_else(|err| panic!("{err}"));
        assert!(early.is_empty(), "nothing to say yet: {early:?}");

        let told = watcher
            .tick(&mux, &env, at + ORCHESTRATOR_BLOCKED_AFTER_MS + 1)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(told.len(), 1, "one line, once: {told:?}");
        assert!(told[0].contains("waiting on its own prompt"), "{}", told[0]);

        for step in 2..6 {
            let again = watcher
                .tick(&mux, &env, at + ORCHESTRATOR_BLOCKED_AFTER_MS * step)
                .unwrap_or_else(|err| panic!("{err}"));
            assert!(again.is_empty(), "said it again: {again:?}");
        }

        let (_, events) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        let escalations = events
            .iter()
            .filter(|event| match &event.kind {
                EventKind::Escalated { body, .. } => body.contains("waiting on its own prompt"),
                _ => false,
            })
            .count();
        assert_eq!(escalations, 1, "one escalation for one wait");
        assert!(prompts(&mux).is_empty(), "{:?}", prompts(&mux));
    }

    /// The same escalation body for a task is one notice, not one per tick.
    #[test]
    fn a_repeated_escalation_body_is_noticed_once() {
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh"]);
        let mux = mux_with_workspace(&scratch);
        record_orchestrator(&mux, &ctx, &scratch);
        let escalate = |body: &str| {
            ctx.commit(EventKind::Escalated {
                task: Some("T1".to_string()),
                body: body.to_string(),
                default_action: "retry".to_string(),
            })
            .unwrap_or_else(|err| panic!("{err}"));
        };
        let mut watcher = Watcher::new(Policy::default());
        let tick = |watcher: &mut Watcher, now: u64| {
            watcher
                .tick(&mux, &env, now)
                .unwrap_or_else(|err| panic!("{err}"));
        };

        escalate("the reviewer never wrote its findings");
        tick(&mut watcher, 1_700_000_000_000);
        assert_eq!(prompts(&mux).len(), 1, "the first one is news");
        mux.take_calls();

        escalate("the reviewer never wrote its findings");
        tick(&mut watcher, 1_700_000_010_000);
        assert!(
            prompts(&mux).is_empty(),
            "the same news was repeated: {:?}",
            prompts(&mux)
        );

        // Something else happened for the task, so the next one is news again.
        escalate("the reviewer's tab is gone as well");
        tick(&mut watcher, 1_700_000_020_000);
        let sent = prompts(&mux);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].1.contains("the reviewer's tab is gone as well"));
    }

    /// A run with the default two review rounds, and a clock far past any grace.
    fn run(merge: MergePolicy) -> Run<'static> {
        static NONE: BTreeMap<String, u32> = BTreeMap::new();
        Run {
            merge,
            review_rounds: 2,
            allowances: &NONE,
            must_fix: Severity::Major,
            now_ms: u64::MAX / 2,
        }
    }

    /// The stall reason counts the allowance (configured plus granted rounds),
    /// as the planner does: two failed rounds of a task granted two more are
    /// not "no round is left".
    #[test]
    fn a_stall_reason_counts_the_granted_rounds() {
        let failed = |seq: u64, attempt: u32, title: &str| {
            ev(
                seq,
                EventKind::GateFailed {
                    task: "T1".to_string(),
                    attempt,
                    gate: REVIEW_GATE.to_string(),
                    findings: vec![Finding {
                        severity: Severity::Major,
                        title: title.to_string(),
                        location: None,
                        detail: String::new(),
                    }],
                    source: None,
                },
            )
        };
        let events = vec![failed(1, 1, "one"), failed(2, 2, "two")];
        let spent = review_stall(&events, "T1", run(MergePolicy::Auto));
        assert_eq!(spent.as_deref(), Some("no round is left"));
        let granted: BTreeMap<String, u32> = BTreeMap::from([("T1".to_string(), 4)]);
        let mut with_grant = run(MergePolicy::Auto);
        with_grant.allowances = &granted;
        assert_eq!(review_stall(&events, "T1", with_grant), None);
        let repeat = vec![failed(1, 1, "same"), failed(2, 2, "same")];
        assert_eq!(
            review_stall(&repeat, "T1", with_grant).as_deref(),
            Some("the same finding came back, with 2 round(s) left")
        );
    }

    /// Every action the orchestrator can be told about names its own command.
    #[test]
    fn each_action_names_the_command_that_does_it() {
        let review = |passed: bool, seq: u64| {
            let kind = if passed {
                EventKind::GatePassed {
                    task: "T1".to_string(),
                    attempt: 1,
                    gate: REVIEW_GATE.to_string(),
                    findings: Vec::new(),
                    source: None,
                }
            } else {
                EventKind::GateFailed {
                    task: "T1".to_string(),
                    attempt: 1,
                    gate: REVIEW_GATE.to_string(),
                    findings: Vec::new(),
                    source: None,
                }
            };
            ev(seq, kind)
        };
        let plan = ev(
            1,
            EventKind::TaskAdded {
                task: "T1".to_string(),
                title: "one".to_string(),
                scope: Vec::new(),
                acceptance: Vec::new(),
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
        );
        // Routine: the tick lands it (or sends it back) by itself, so neither a
        // passed review under `auto` nor a failed one is typed into the chat.
        let passed = notices(
            &[plan.clone(), review(true, 2)],
            None,
            run(MergePolicy::Auto),
        );
        assert!(passed.is_empty(), "{passed:?}");
        let failed = notices(
            &[plan.clone(), review(false, 2)],
            None,
            run(MergePolicy::Auto),
        );
        assert!(failed.is_empty(), "{failed:?}");
        // Under `ask` the person is the one who lands it, and in the desktop nobody
        // types a command: the line tells the coordinator to point at the Accept button.
        let asked = notices(
            &[plan.clone(), review(true, 2)],
            None,
            run(MergePolicy::Ask),
        );
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(
            asked[0]
                .line
                .contains("Review and Accept it in the Tasks pane"),
            "{}",
            asked[0].line
        );
        assert!(
            !asked[0].line.contains("shprd approve"),
            "{}",
            asked[0].line
        );
        assert!(
            !asked[0].line.contains("shprd agent integrate"),
            "the pre-M9 flow is gone: {}",
            asked[0].line
        );
        let integrated = notices(
            &[
                plan,
                ev(
                    2,
                    EventKind::Integrated {
                        task: "T1".to_string(),
                        commits: Vec::new(),
                    },
                ),
            ],
            None,
            run(MergePolicy::Auto),
        );
        assert_eq!(integrated.len(), 1, "{integrated:?}");
        assert_eq!(
            integrated[0].line,
            "all tasks integrated: shprd gate, then shprd land"
        );
    }

    /// SHP-30: a permission card whose prompt is gone (the hook behind it died:
    /// answered in the pane, auto-declined, or the agent moved on) closes within
    /// one watch pass, while one whose hook still waits stays open.
    #[test]
    fn a_permission_card_closes_when_its_prompt_is_gone() {
        use shprd_core::ask::{Ask, AskKind, AskQueue};
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh", "pi"]);
        let mux = mux_with_workspace(&scratch);
        let queue = AskQueue::for_repo(&ctx.root);
        let raise = |id: &str, pid: u32| {
            let ask = Ask::new(id, "T1", AskKind::Permission, "Run: cargo test", 1_000)
                .with_options(vec!["Allow".to_string(), "Deny".to_string()])
                .expires_at(4_102_444_800_000);
            queue.raise(&ask).unwrap_or_else(|err| panic!("{err}"));
            queue
                .set_owner("T1", id, pid)
                .unwrap_or_else(|err| panic!("{err}"));
            ctx.commit(EventKind::AskRaised {
                task: "T1".to_string(),
                ask: id.to_string(),
                ask_kind: AskKind::Permission,
                text: "Run: cargo test".to_string(),
                options: vec!["Allow".to_string(), "Deny".to_string()],
                created_at_ms: 1_000,
                expires_at_ms: ask.expires_at_ms,
            })
            .unwrap_or_else(|err| panic!("{err}"));
        };
        // A hook that has exited, reaped so its pid is free.
        let mut gone = std::process::Command::new("true")
            .spawn()
            .unwrap_or_else(|err| panic!("{err}"));
        let dead = gone.id();
        gone.wait().unwrap_or_else(|err| panic!("{err}"));
        raise("gone", dead);
        raise("waiting", std::process::id());

        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        let answer_of = |id: &str| {
            state.asks[&("T1".to_string(), id.to_string())]
                .answer
                .as_ref()
                .map(|a| a.text.clone())
        };
        assert_eq!(
            answer_of("gone").as_deref(),
            Some(shprd_core::state::CLOSED_PROMPT_GONE)
        );
        assert_eq!(answer_of("waiting"), None, "a live hook keeps its card");
    }

    /// NS3: the service has no `shprd watch`, so its pass runs `sweep`; a card
    /// whose hook is gone closes there, and one whose hook waits stays.
    #[test]
    fn the_sweep_closes_a_card_whose_hook_is_gone() {
        use shprd_core::ask::{Ask, AskKind, AskQueue};
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh", "pi"]);
        let mux = mux_with_workspace(&scratch);
        let queue = AskQueue::for_repo(&ctx.root);
        let raise = |id: &str, pid: u32| {
            let ask = Ask::new(id, "T1", AskKind::Permission, "Run: cargo test", 1_000)
                .with_options(vec!["Allow".to_string(), "Deny".to_string()])
                .expires_at(4_102_444_800_000);
            queue.raise(&ask).unwrap_or_else(|err| panic!("{err}"));
            queue
                .set_owner("T1", id, pid)
                .unwrap_or_else(|err| panic!("{err}"));
            ctx.commit(EventKind::AskRaised {
                task: "T1".to_string(),
                ask: id.to_string(),
                ask_kind: AskKind::Permission,
                text: "Run: cargo test".to_string(),
                options: vec!["Allow".to_string(), "Deny".to_string()],
                created_at_ms: 1_000,
                expires_at_ms: ask.expires_at_ms,
            })
            .unwrap_or_else(|err| panic!("{err}"));
        };
        let mut gone = std::process::Command::new("true")
            .spawn()
            .unwrap_or_else(|err| panic!("{err}"));
        let dead = gone.id();
        gone.wait().unwrap_or_else(|err| panic!("{err}"));
        raise("gone", dead);
        raise("waiting", std::process::id());

        let mut watcher = Watcher::new(Policy::default());
        let lines = watcher.sweep(&mux, &env, 1_700_000_000_000);
        let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        let answer_of = |id: &str| {
            state.asks[&("T1".to_string(), id.to_string())]
                .answer
                .as_ref()
                .map(|a| a.text.clone())
        };
        assert_eq!(
            answer_of("gone").as_deref(),
            Some(shprd_core::state::CLOSED_PROMPT_GONE),
            "{lines:?}"
        );
        assert_eq!(answer_of("waiting"), None, "a live hook keeps its card");
    }

    /// SHP-23: a question whose hook is gone stays open for the person (their
    /// answer is recorded and the next brief carries it); a card the log closed
    /// (a landing) is closed in the queue too, so `ask list` no longer shows it.
    #[test]
    fn a_question_with_a_gone_hook_stays_open_and_a_log_closed_card_leaves_the_queue() {
        use shprd_core::ask::{Ask, AskKind, AskQueue};
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh", "pi"]);
        let mux = mux_with_workspace(&scratch);
        let queue = AskQueue::for_repo(&ctx.root);
        let mut gone = std::process::Command::new("true")
            .spawn()
            .unwrap_or_else(|err| panic!("{err}"));
        let dead = gone.id();
        gone.wait().unwrap_or_else(|err| panic!("{err}"));
        let ask = Ask::new("q1", "T1", AskKind::Question, "which one?", 1_000)
            .with_options(vec!["a".to_string(), "b".to_string()])
            .expires_at(4_102_444_800_000);
        queue.raise(&ask).unwrap_or_else(|err| panic!("{err}"));
        queue
            .set_owner("T1", "q1", dead)
            .unwrap_or_else(|err| panic!("{err}"));
        let raised = |id: &str| EventKind::AskRaised {
            task: "T1".to_string(),
            ask: id.to_string(),
            ask_kind: AskKind::Question,
            text: "which one?".to_string(),
            options: vec!["a".to_string(), "b".to_string()],
            created_at_ms: 1_000,
            expires_at_ms: Some(4_102_444_800_000),
        };
        ctx.commit(raised("q1"))
            .unwrap_or_else(|err| panic!("{err}"));
        // A second card the log answered without the queue knowing (a landing's
        // closing is folded the same way).
        let other = Ask::new("q2", "T1", AskKind::Question, "which one?", 1_000)
            .with_options(vec!["a".to_string(), "b".to_string()])
            .expires_at(4_102_444_800_000);
        queue.raise(&other).unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(raised("q2"))
            .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::AskAnswered {
            task: "T1".to_string(),
            ask: "q2".to_string(),
            answer: "a".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));

        let mut watcher = Watcher::new(Policy::default());
        let lines = watcher.sweep(&mux, &env, 1_700_000_000_000);
        let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        assert!(
            state.asks[&("T1".to_string(), "q1".to_string())]
                .answer
                .is_none(),
            "a question stays open after its hook is gone: {lines:?}"
        );
        assert!(
            matches!(queue.answer_of("T1", "q1"), Ok(None)),
            "no answer file was made for the open question"
        );
        let closed = queue
            .answer_of("T1", "q2")
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("the landed task's card has an answer file: {lines:?}"));
        assert_eq!(closed.text, "a");
    }

    /// SHP-23: a question the person answered in the worker's own terminal (or
    /// the coordinator relayed there) closes its card with that answer once the
    /// worker's record shows it; a question still waiting stays open.
    #[test]
    fn a_question_answered_in_the_workers_terminal_closes_its_card() {
        use shprd_core::ask::{Ask, AskKind, AskQueue};
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let mut env = scratch.env(&ctx, &["sh", "pi"]);
        env.transcript_roots = shprd_agents::transcript::Roots::new(scratch.home.path(), None);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        let worktree = state.tasks["T1"].attempts[0].worktree.clone();
        let queue = AskQueue::for_repo(&ctx.root);
        // "late" has the words of an old, answered dialog but was raised long
        // after it (by `ask raise`, with no dialog of its own): it stays open.
        for (id, text, at) in [
            ("answered", "Which host?", 1_000),
            ("waiting", "Which port?", 1_000),
            ("late", "Which host?", 1_000_000_000_000),
        ] {
            let ask = Ask::new(id, "T1", AskKind::Question, text, at)
                .with_options(vec!["a".to_string(), "b".to_string()])
                .expires_at(4_102_444_800_000);
            queue.raise(&ask).unwrap_or_else(|err| panic!("{err}"));
            ctx.commit(EventKind::AskRaised {
                task: "T1".to_string(),
                ask: id.to_string(),
                ask_kind: AskKind::Question,
                text: text.to_string(),
                options: vec!["a".to_string(), "b".to_string()],
                created_at_ms: at,
                expires_at_ms: Some(4_102_444_800_000),
            })
            .unwrap_or_else(|err| panic!("{err}"));
        }
        // The worker's record: both questions asked, only the first answered
        // (in words that are not one of the card's choices).
        let call = |id: &str, question: &str| {
            serde_json::json!({"type": "assistant", "timestamp": "1970-01-01T00:00:01Z",
                "message": {"role": "assistant",
                "content": [{"type": "tool_use", "id": id, "name": "AskUserQuestion",
                "input": {"questions": [{"header": "Q", "question": question,
                    "multiSelect": false, "options": [{"label": "a", "description": ""}]}]}}]}})
        };
        let result = serde_json::json!({"type": "user", "message": {"role": "user",
            "content": [{"type": "tool_result", "tool_use_id": "t1", "content":
            "User has answered your questions: \"Which host?\"=\"use the second one\". You can now continue with the user's answers in mind."}]}});
        let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, Path::new(&worktree));
        let dir = env
            .transcript_roots
            .claude_dir()
            .join("projects")
            .join(slug);
        std::fs::create_dir_all(&dir).unwrap_or_else(|err| panic!("{err}"));
        std::fs::write(
            dir.join("s.jsonl"),
            format!(
                "{}\n{}\n{}\n",
                call("t1", "Which host?"),
                call("t2", "Which port?"),
                result
            ),
        )
        .unwrap_or_else(|err| panic!("{err}"));

        let mut watcher = Watcher::new(Policy::default());
        let lines = watcher.sweep(&mux, &env, 1_700_000_000_000);
        let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        let answer_of = |id: &str| {
            state.asks[&("T1".to_string(), id.to_string())]
                .answer
                .as_ref()
                .map(|a| a.text.clone())
        };
        assert_eq!(
            answer_of("answered").as_deref(),
            Some("use the second one"),
            "{lines:?}"
        );
        assert_eq!(answer_of("waiting"), None, "a waiting question stays open");
        assert_eq!(
            answer_of("late"),
            None,
            "an older dialog's answer is not its"
        );
        let closed = queue
            .answer_of("T1", "answered")
            .unwrap_or_else(|err| panic!("{err}"))
            .unwrap_or_else(|| panic!("the queue holds the answer too"));
        assert_eq!(closed.text, "use the second one");
    }

    /// NS24: only the lines under the last marker count, so an answered prompt
    /// in the scrollback does not keep a card open, and a live dialog does.
    #[test]
    fn an_answered_prompt_in_the_scrollback_is_not_a_waiting_prompt() {
        let live = "output\nDo you want to proceed?\n 1. Yes\n 2. No\nEsc to cancel";
        assert!(screen_shows_prompt(live));
        let mut answered = String::from("Do you want to proceed?\n 1. Yes\nEsc to cancel\n");
        for n in 0..30 {
            answered.push_str(&format!("agent output line {n}\n"));
        }
        assert!(
            !screen_shows_prompt(&answered),
            "output below the last marker means it was answered"
        );
        assert!(!screen_shows_prompt("just a shell\n$ "));
    }

    /// SHP-30: a prompt answered in the pane while its hook still waits closes
    /// the card in one pass; a prompt still on screen keeps it open.
    #[test]
    fn a_permission_card_closes_when_the_pane_no_longer_shows_its_prompt() {
        use shprd_core::ask::{Ask, AskKind, AskQueue};
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh", "pi"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let pane = pane_of_tab(&mux, &scratch, &tab_id(&env));
        let queue = AskQueue::for_repo(&ctx.root);
        // The hook (this process) stays alive throughout.
        let ask = Ask::new("live", "T1", AskKind::Permission, "Run: cargo test", 1_000)
            .with_options(vec!["Allow".to_string(), "Deny".to_string()])
            .expires_at(4_102_444_800_000);
        queue.raise(&ask).unwrap_or_else(|err| panic!("{err}"));
        // No owner recorded: only then does the pane speak for the card.
        ctx.commit(EventKind::AskRaised {
            task: "T1".to_string(),
            ask: "live".to_string(),
            ask_kind: AskKind::Permission,
            text: "Run: cargo test".to_string(),
            options: vec!["Allow".to_string(), "Deny".to_string()],
            created_at_ms: 1_000,
            expires_at_ms: ask.expires_at_ms,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        let answered = || {
            let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
            state.asks[&("T1".to_string(), "live".to_string())]
                .answer
                .as_ref()
                .map(|a| a.text.clone())
        };
        let mut watcher = Watcher::new(Policy::default());
        mux.set_screen(
            &pane,
            "Bash command\ncargo test\nDo you want to proceed?\n1. Yes",
        );
        watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(answered(), None, "a prompt on screen keeps its card");
        // Resolved in the pane, without the board.
        mux.set_screen(&pane, "ran cargo test\nall green");
        watcher
            .tick(&mux, &env, 1_700_000_005_000)
            .unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(
            answered().as_deref(),
            Some(shprd_core::state::CLOSED_PROMPT_GONE)
        );
    }

    /// MS10: a card whose hook pid is alive is never closed, whatever the pane
    /// shows: the hook may still read its answer.
    #[test]
    fn a_card_with_a_live_hook_is_not_closed_whatever_the_pane_shows() {
        use shprd_core::ask::{Ask, AskKind, AskQueue};
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh", "pi"]);
        let mux = mux_with_workspace(&scratch);
        seed(&mux, &env);
        let pane = pane_of_tab(&mux, &scratch, &tab_id(&env));
        let queue = AskQueue::for_repo(&ctx.root);
        let ask = Ask::new("owned", "T1", AskKind::Permission, "Run: cargo test", 1_000)
            .with_options(vec!["Allow".to_string(), "Deny".to_string()])
            .expires_at(4_102_444_800_000);
        queue.raise(&ask).unwrap_or_else(|err| panic!("{err}"));
        queue
            .set_owner("T1", "owned", std::process::id())
            .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::AskRaised {
            task: "T1".to_string(),
            ask: "owned".to_string(),
            ask_kind: AskKind::Permission,
            text: "Run: cargo test".to_string(),
            options: vec!["Allow".to_string(), "Deny".to_string()],
            created_at_ms: 1_000,
            expires_at_ms: ask.expires_at_ms,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        mux.set_screen(&pane, "ran cargo test\nall green");
        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        assert!(
            state.asks[&("T1".to_string(), "owned".to_string())]
                .answer
                .is_none()
        );
        assert!(matches!(queue.answer_of("T1", "owned"), Ok(None)));
    }

    /// MA15: a failed queue write commits nothing: a card already answered in
    /// the queue (by a person) is not also closed in the ledger.
    #[test]
    fn a_failed_queue_write_commits_no_closing() {
        use shprd_core::ask::{Ask, AskKind, AskQueue};
        let scratch = Scratch::new();
        let ctx = scratch.ctx();
        let env = scratch.env(&ctx, &["sh", "pi"]);
        let mux = mux_with_workspace(&scratch);
        let queue = AskQueue::for_repo(&ctx.root);
        let ask = Ask::new("w", "T1", AskKind::Permission, "Run: cargo test", 1_000)
            .with_options(vec!["Allow".to_string(), "Deny".to_string()])
            .expires_at(4_102_444_800_000);
        queue.raise(&ask).unwrap_or_else(|err| panic!("{err}"));
        let mut gone = std::process::Command::new("true")
            .spawn()
            .unwrap_or_else(|err| panic!("{err}"));
        let dead = gone.id();
        gone.wait().unwrap_or_else(|err| panic!("{err}"));
        queue
            .set_owner("T1", "w", dead)
            .unwrap_or_else(|err| panic!("{err}"));
        ctx.commit(EventKind::AskRaised {
            task: "T1".to_string(),
            ask: "w".to_string(),
            ask_kind: AskKind::Permission,
            text: "Run: cargo test".to_string(),
            options: vec!["Allow".to_string(), "Deny".to_string()],
            created_at_ms: 1_000,
            expires_at_ms: ask.expires_at_ms,
        })
        .unwrap_or_else(|err| panic!("{err}"));
        // Make the queue write fail: an answer file already stands in the way
        // that the pre-check cannot see (a directory in its place).
        let path = queue
            .answer_path("T1", "w")
            .unwrap_or_else(|err| panic!("{err}"));
        std::fs::create_dir_all(&path).unwrap_or_else(|err| panic!("{err}"));
        let mut watcher = Watcher::new(Policy::default());
        watcher
            .tick(&mux, &env, 1_700_000_000_000)
            .unwrap_or_else(|err| panic!("{err}"));
        let (state, _) = ctx.load().unwrap_or_else(|err| panic!("{err}"));
        assert!(
            state.asks[&("T1".to_string(), "w".to_string())]
                .answer
                .is_none(),
            "nothing is committed when the queue write fails"
        );
    }

    #[test]
    fn a_hand_in_notice_carries_what_the_log_says_the_worker_asked() {
        // SHPR-83: a coordinator said "T1's worker never asked you" about an ask the person
        // had answered, because nothing it read said so.
        let events = vec![
            ev(
                1,
                EventKind::TaskAdded {
                    task: "T1".into(),
                    title: "t".into(),
                    scope: vec!["a".into()],
                    acceptance: vec!["x".into()],
                    deps: vec![],
                    tags: vec![],
                    skills: vec![],
                },
            ),
            ev(
                2,
                EventKind::AskRaised {
                    task: "T1".into(),
                    ask: "a1".into(),
                    ask_kind: shprd_core::ask::AskKind::Question,
                    text: "What should dividing by zero do?".into(),
                    options: vec![],
                    created_at_ms: 0,
                    expires_at_ms: None,
                },
            ),
            ev(
                3,
                EventKind::AskAnswered {
                    task: "T1".into(),
                    ask: "a1".into(),
                    answer: "Raise ZeroDivisionError".into(),
                },
            ),
        ];
        let said = ask_history(&events, "T1");
        assert!(said.contains("asked the person"), "{said}");
        assert!(said.contains("Raise ZeroDivisionError"), "{said}");
        assert!(said.contains("never say it did not ask"), "{said}");
        assert_eq!(ask_history(&events, "T2"), "");
    }
    /// Item 13: a worker that handed in `completed` and then exited has
    /// finished; only a worker that never handed in (or handed in another
    /// attempt) counts as one that died.
    #[test]
    fn a_completed_hand_in_makes_the_exit_a_finish() {
        let report = |attempt: u32, status: ReportStatus| Event {
            seq: 1,
            at_ms: 1_700_000_000_000,
            actor: Actor::Engine,
            kind: EventKind::Reported {
                task: "T1".to_string(),
                attempt,
                status,
                summary: String::new(),
                tests: Vec::new(),
                checks: Vec::new(),
                changed_paths: Vec::new(),
                commit: None,
                skills_used: Vec::new(),
                proofs: Vec::new(),
            },
        };
        assert!(!handed_in_completed(&[], "T1", 1));
        assert!(handed_in_completed(
            &[report(1, ReportStatus::Completed)],
            "T1",
            1
        ));
        assert!(!handed_in_completed(
            &[report(1, ReportStatus::Failed)],
            "T1",
            1
        ));
        assert!(!handed_in_completed(
            &[report(1, ReportStatus::Completed)],
            "T1",
            2
        ));
        assert!(!handed_in_completed(
            &[report(1, ReportStatus::Completed)],
            "T2",
            1
        ));
    }

    /// Item 13: the finished worker's exit is a recorded line, written once.
    #[test]
    fn a_finished_workers_exit_is_recorded_once() {
        let status = |task: &str, message: String| Event {
            seq: 2,
            at_ms: 1_700_000_000_000,
            actor: Actor::Engine,
            kind: EventKind::TaskStatus {
                task: task.to_string(),
                message,
                progress: None,
            },
        };
        assert!(!exit_recorded_for(&[], "T1"));
        let line = format!(
            "{FINISHED_EXIT_PREFIX}; exit 0; {}",
            quit_request_note(false)
        );
        assert!(exit_recorded_for(&[status("T1", line.clone())], "T1"));
        assert!(!exit_recorded_for(&[status("T2", line)], "T1"));
        assert!(!exit_recorded_for(
            &[status("T1", "reading code".to_string())],
            "T1"
        ));
    }

    /// The finished-exit line says whether shprd asked the worker to quit.
    #[test]
    fn the_finished_exit_line_records_whether_shprd_asked() {
        let stopped = |task: &str, attempt: u32| Event {
            seq: 3,
            at_ms: 1_700_000_000_000,
            actor: Actor::Engine,
            kind: EventKind::TaskStopped {
                task: task.to_string(),
                attempt,
            },
        };
        assert!(!shprd_asked_to_quit(&[], "T1", 1));
        assert!(shprd_asked_to_quit(&[stopped("T1", 1)], "T1", 1));
        assert!(!shprd_asked_to_quit(&[stopped("T1", 1)], "T1", 2));
        assert!(!shprd_asked_to_quit(&[stopped("T2", 1)], "T1", 1));
        assert!(quit_request_note(true).contains("asked it to quit"));
        assert!(quit_request_note(false).contains("did not ask"));
        assert_ne!(quit_request_note(true), quit_request_note(false));
    }
}
