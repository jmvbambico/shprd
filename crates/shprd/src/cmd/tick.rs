//! `shprd tick`: run the service's advance pass once, here and now.
//!
//! The service runs this same pass on an interval (`shprd serve`). The verb
//! exists for the two cases a loop does not cover: a human who wants to see what
//! the next pass would do without waiting for it, and a script that drives a run
//! where nothing is serving.
//!
//! With `--json` it prints the actions and their results as one document:
//!
//! ```json
//! {
//!   "run": "m9",                      // the run it advanced, when there is one
//!   "steps": [
//!     {
//!       "action": "start",            // start | review | verdict | land
//!                                     // | mark_landed | needs_you | send_back
//!                                     // | escalate | nudge | backup | give_up
//!       "task": "T1",
//!       "ok": true,
//!       "detail": "started T1·a1 with claude in ...",
//!       "seq": 42                     // the log line it appended, when it did
//!     }
//!   ]
//! }
//! ```
//!
//! A pass that told the coordinator something carries it too, one entry per
//! space, with the lines that were typed into its pane:
//!
//! ```json
//! { "steps": [], "news": [{ "space": "shprd", "lines": ["<shprd-news …>…"] }] }
//! ```
//!
//! A repository with no remote, or no forge, lands its tasks on the run's
//! integration branch in shprd's own worktree instead of through a pull
//! request; the policy is the same one a forge landing reads.
//!
//! Without JSON, one line per action and one per told line. A pass whose steps
//! all worked exits 0; one that could not read the run exits 1. A step that
//! failed is printed and stays in the report — it never stops the other steps,
//! so it is not the verb's own failure.

use shprd_core::state::TaskStatus;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::anyhow;
use shprd_core::config;
use shprd_core::event::Actor;
use shprd_git::forge::{Forge, GhForge};
use shprd_git::forge_cache::CachingForge;
use shprd_mux::Host;
use shprd_server::{NewsDesk, Starter, TickReport, Worker};

use crate::cli::TickArgs;
use crate::ctx::{CliError, Ctx, resolve_home};

/// Environment variable naming a scripted forge, used by the integration tests.
///
/// Production runs always use `gh`; only a test sets this, and then every forge
/// call goes to the script named here instead of the network. It is the same
/// variable `shprd land` honours, so a test drives one forge through both paths.
#[cfg(debug_assertions)]
pub const FAKE_FORGE_ENV: &str = "SHPRD_FAKE_FORGE";

/// The roots the agent CLIs write their records under: the environment they
/// inherit (`HOME`, `XDG_DATA_HOME`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME`), which
/// is not the engine's own home. A process with no `HOME` falls back to the
/// engine's home, as the transcript routes do.
pub(crate) fn agent_roots(engine_home: &Path) -> shprd_agents::transcript::Roots {
    let base: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let roots = shprd_agents::transcript::Roots::for_launch(&base);
    if roots.home.as_os_str().is_empty() {
        shprd_agents::transcript::Roots::at(engine_home)
    } else {
        roots
    }
}

/// Where the agent programs keep their history, read from the harness
/// definitions the binary resolved; `None` for a record-only pass or when the
/// definitions cannot be read.
pub(crate) fn harness_history(home: &Path) -> Option<shprd_server::history::HarnessHistory> {
    if record_only() {
        return None;
    }
    let specs = crate::ctx::resolve_data_dir().harness_specs().ok()?;
    Some(shprd_server::history::HarnessHistory {
        specs,
        roots: agent_roots(home),
        quiet: shprd_server::history::QUIET,
    })
}

/// Runs one advance pass.
pub fn tick_verb(ctx: &Ctx, args: &TickArgs, home: Option<&Path>) -> Result<(), CliError> {
    let home = resolve_home(home)?;
    if crate::cmd::drive_guard::check_tick(ctx, &home)? {
        println!("{}", crate::cmd::drive_guard::TICK_DEFERRED);
        return Ok(());
    }
    let config = load_config(ctx, &home)?;
    let worker = worker(ctx, &home, config)?;
    let report = worker
        .tick()
        .map_err(|err| CliError::other(anyhow!(err).context("running a tick pass")))?;
    print_report(ctx, args, &report);
    Ok(())
}

/// The worker one pass runs against: the repo's log, the real forge and host,
/// and the binary's own spawn path.
pub(crate) fn worker(ctx: &Ctx, home: &Path, config: config::Config) -> Result<Worker, CliError> {
    let host: std::sync::Arc<dyn Host> = std::sync::Arc::from(crate::cmd::spawn::real_mux());
    worker_with_hub(ctx, home, config, shprd_server::hub::Hub::new(), host)
}

/// [`worker`], publishing its writes on `hub`.
///
/// `shprd serve` passes the service's own counter, so a pass's writes wake the
/// long polls and sockets an open page waits on. The `tick` verb has nobody
/// waiting on it and passes a fresh one.
pub(crate) fn worker_with_hub(
    ctx: &Ctx,
    home: &Path,
    config: config::Config,
    hub: shprd_server::hub::Hub,
    host: std::sync::Arc<dyn Host>,
) -> Result<Worker, CliError> {
    let repo = ctx.root.clone();
    let actor = shprd_core::event::Actor::Engine;
    let forge: shprd_server::SharedForge =
        std::sync::Arc::from(forge(&repo, &crate::cmd::land::gh_user(home, &repo))?);
    // The live overlay is the host's word: a task with an agent in its tab is
    // at work, and a pass must not land a commit an agent is still writing. A
    // host that cannot be asked answers "nothing is live", which is what a
    // record-only start in a test also reports.
    let live_repo = repo.display().to_string();
    let live_home = home.to_path_buf();
    let live_host = std::sync::Arc::clone(&host);
    let live: shprd_server::LiveFn = std::sync::Arc::new(move |state| {
        if record_only() {
            return Default::default();
        }
        if Path::new(&live_repo).file_name().is_none() {
            return Default::default();
        }
        crate::cmd::spawn::live_tasks(&*live_host, &live_home, state)
    });
    let idle_repo = repo.display().to_string();
    let idle_home = home.to_path_buf();
    let idle_host = std::sync::Arc::clone(&host);
    let idle: shprd_server::IdleFn = std::sync::Arc::new(move |state| {
        if record_only() || Path::new(&idle_repo).file_name().is_none() {
            return Default::default();
        }
        crate::cmd::spawn::idle_tasks(&*idle_host, &idle_home, state)
    });
    let blocked_repo = repo.display().to_string();
    let blocked_home = home.to_path_buf();
    let blocked_host = std::sync::Arc::clone(&host);
    let blocked: shprd_server::StatesFn = std::sync::Arc::new(move |state| {
        if record_only() || Path::new(&blocked_repo).file_name().is_none() {
            return Default::default();
        }
        crate::cmd::spawn::odd_states(&*blocked_host, &blocked_home, state)
    });
    let checked_repo = repo.display().to_string();
    let checked_home = home.to_path_buf();
    let checked_host = std::sync::Arc::clone(&host);
    let checked: shprd_server::CheckedLiveFn = std::sync::Arc::new(move |state| {
        if record_only() || Path::new(&checked_repo).file_name().is_none() {
            return Some(Default::default());
        }
        crate::cmd::spawn::live_tasks_checked(&*checked_host, &checked_home, state)
    });
    let reading_repo = repo.display().to_string();
    let reading_home = home.to_path_buf();
    let reading_host = std::sync::Arc::clone(&host);
    let reading: shprd_server::ReadingFn = std::sync::Arc::new(move |state| {
        if record_only() || Path::new(&reading_repo).file_name().is_none() {
            return Some(Default::default());
        }
        crate::cmd::spawn::host_reading(&*reading_host, &reading_home, state)
    });
    let facts: std::sync::Arc<dyn shprd_server::FactsSource> = std::sync::Arc::new(
        shprd_server::LiveFacts::new(forge.clone(), live)
            .with_idle(idle)
            .with_blocked(blocked)
            .with_checked(checked)
            .with_reading(reading)
            .with_clock_file(
                shprd_server::repo_state_dir(&crate::ctx::resolve_state_home(home), &repo)
                    .join("checks-clock"),
            ),
    );
    let spawn_home = home.to_path_buf();
    let spawn_actor = actor.clone();
    let start: Starter = std::sync::Arc::new(move |repo: &Path, task: &str| {
        let spawn_ctx = Ctx::new(repo.to_path_buf(), spawn_actor.clone(), false, true);
        start_once(&spawn_ctx, &spawn_home, repo, task)
    });
    // A landing clash goes to the attempt's own worker first: typed into the
    // session it still has open, else its program resumed on the session it
    // left. No host, no fix: the clash then goes back for a fresh attempt.
    let fix_home = home.to_path_buf();
    let fix_host = std::sync::Arc::clone(&host);
    let fix_actor = actor.clone();
    let fix_clash: Option<shprd_server::ClashFixer> = (!record_only()).then(|| {
        std::sync::Arc::new(move |repo: &Path, task: &str, message: &str| {
            crate::cmd::clash_fix::deliver(&*fix_host, repo, &fix_home, &fix_actor, task, message)
        }) as shprd_server::ClashFixer
    });
    // The engine starts the reviewer on a hand-in, as `shprd agent review` does:
    // the closure is that verb's own `review()`, so the cross-vendor rule, the
    // packet, the brief and the kickoff cannot drift between the two callers. A
    // pass plans a review step only when the settings name a reviewer (the
    // service asks on every pass) and the caller is not record-only.
    let review_home = home.to_path_buf();
    let review_actor = actor.clone();
    let review: Option<shprd_server::Reviewer> = (!record_only()).then(|| {
        std::sync::Arc::new(move |repo: &Path, task: &str| {
            let review_ctx = Ctx::new(repo.to_path_buf(), review_actor.clone(), false, true);
            crate::cmd::review::review_for_tick(&review_ctx, &review_home, task)
        }) as shprd_server::Reviewer
    });
    // A verdict closes the reviewer's tab, and the tab belongs to the host, so a
    // pass that decides a review calls the same `review::close_reviewer` the
    // verb does. A record-only pass has no tabs at all.
    let close_home = home.to_path_buf();
    let close_reviewer_host = std::sync::Arc::clone(&host);
    let close_reviewer: Option<shprd_server::ReviewCloser> = (!record_only()).then(|| {
        std::sync::Arc::new(move |repo: &Path, task: &str, attempt: u32| {
            close_reviewer_and_copy(&*close_reviewer_host, repo, &close_home, task, attempt)
        }) as shprd_server::ReviewCloser
    });
    // A reviewer whose account is spent hands its review to the next reviewer in
    // the settings list on the pass that sees it, through the same `review()`.
    let switch_home = home.to_path_buf();
    let switch_host = std::sync::Arc::clone(&host);
    let switch_actor = actor.clone();
    let switch_reviewers: Option<shprd_server::ReviewSwitcher> = (!record_only()).then(|| {
        std::sync::Arc::new(move |repo: &Path| {
            let ctx = Ctx::new(repo.to_path_buf(), switch_actor.clone(), false, true);
            crate::cmd::review::switch_exhausted(&*switch_host, &ctx, &switch_home)
        }) as shprd_server::ReviewSwitcher
    });
    // A review past the stuck threshold is looked at before a card is raised: a
    // working reviewer raises nothing, a gone or idle one is restarted once.
    let probe_home = home.to_path_buf();
    let probe_host = std::sync::Arc::clone(&host);
    let probe_actor = actor.clone();
    let probe_seen = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let probe_stuck: Option<shprd_server::StuckProbe> = (!record_only()).then(|| {
        std::sync::Arc::new(
            move |repo: &Path, task: &str, attempt: u32, reviewer: &str| {
                let ctx = Ctx::new(repo.to_path_buf(), probe_actor.clone(), false, true);
                crate::cmd::review::probe_stuck(
                    &*probe_host,
                    &ctx,
                    &probe_home,
                    (task, attempt, reviewer),
                    &probe_seen,
                )
            },
        ) as shprd_server::StuckProbe
    });
    // A landing closes the task's whole space, for the same reason and through
    // the same one path `shprd agent integrate` uses: the worker and the
    // reviewer are tabs of it, so one close takes both, and a landed task cannot
    // come back to either. A record-only pass has no spaces at all.
    let close_worker_home = home.to_path_buf();
    let close_worker_host = std::sync::Arc::clone(&host);
    let close_worker: Option<shprd_server::WorkerCloser> = (!record_only()).then(|| {
        std::sync::Arc::new(move |repo: &Path, task: &str| {
            let (run, briefs) = run_and_briefs(repo, &close_worker_home)?;
            crate::cmd::spawn::stop_task_agents(&*close_worker_host, &briefs, &run, task)
                .map_err(|err| err.to_string())
        }) as shprd_server::WorkerCloser
    });
    // The watchdog's sweep, run by the pass: the service has no `shprd watch`
    // beside it, so a card whose prompt is gone and a reviewer that ended with no
    // verdict are looked for here. The watcher keeps its memory (which bad file
    // it already escalated, which reviewer it already asked) across passes.
    let sweep_home = home.to_path_buf();
    let sweep_host = std::sync::Arc::clone(&host);
    let sweeper = std::sync::Mutex::new(crate::cmd::watch::Watcher::new(
        shprd_watch::machine::Policy::default(),
    ));
    let sweep_asks: Option<shprd_server::AskSweeper> = (!record_only()).then(|| {
        std::sync::Arc::new(move |repo: &Path| {
            let ctx = Ctx::new(repo.to_path_buf(), Actor::Engine, false, true);
            let env = match crate::cmd::spawn::build_env(&ctx, Some(&sweep_home)) {
                Ok(env) => env,
                Err(err) => return vec![format!("the sweep has no run to look at: {err}")],
            };
            let Ok(mut watcher) = sweeper.lock() else {
                return Vec::new();
            };
            watcher.sweep(
                &*sweep_host,
                &env,
                shprd_core::log::Clock::now_ms(&shprd_core::log::SystemClock),
            )
        }) as shprd_server::AskSweeper
    });
    // The fallback ladder's host: transcript facts, sign-in probes, and the two
    // effects it may have. A record-only pass has no tabs and no CLIs to probe,
    // so it is not wired there.
    let fallback: Option<shprd_server::FallbackSourceArc> = if record_only() {
        None
    } else {
        // The run is read on each call, not now, so a run that starts after the
        // service does gets its own ladder and briefs directory.
        Some(
            std::sync::Arc::new(crate::cmd::live_fallback::LiveFallback::new(
                &repo,
                home,
                agent_roots(home),
            )) as shprd_server::FallbackSourceArc,
        )
    };
    // The news' delivery: the coordinator's pane, through the host adapter. A
    // record-only pass has no tabs to type into, so it is not wired there.
    let news = if record_only() {
        None
    } else {
        Some(NewsDesk {
            coordinator: Arc::new(crate::cmd::live_news::LiveNews::new(
                Box::new(std::sync::Arc::clone(&host)),
                home,
                &repo,
                agent_roots(home),
            )),
            settle_ms: settle_ms(home, &repo),
            clock: Arc::new(shprd_core::log::SystemClock),
        })
    };
    let local = crate::cmd::land::local_landing(&shprd_git::git::Git::new(&repo));
    Ok(Worker {
        repo,
        home: home.to_path_buf(),
        state_dir: shprd_server::repo_state_dir(&crate::ctx::resolve_state_home(home), &ctx.root),
        config,
        facts,
        fallback,
        forge,
        local,
        start,
        fix_clash,
        review,
        close_reviewer,
        switch_reviewers,
        probe_stuck,
        close_worker,
        sweep_asks,
        actor,
        after_write: None,
        hub,
        news,
        free_space: if record_only() {
            None
        } else {
            Some(shprd_server::disk::df_free_space())
        },
        history: harness_history(home),
    })
}

/// Starts `task` unless another pass already has.
///
/// The service's own tick and a coordinator's `shprd tick` can plan the same
/// start in the same moment. The start lock is held from the fresh read of the
/// log to the spawn, so the second pass waits, then finds the task running and
/// leaves it alone: it is not a failure, and nothing is written about it.
fn start_once(ctx: &Ctx, home: &Path, repo: &Path, task: &str) -> Result<String, String> {
    let name = crate::cmd::spawn::repo_name(repo).map_err(|err| err.to_string())?;
    let (run, _) = run_and_briefs(repo, home)?;
    let lock = crate::cmd::run_lock::lock_start_in(home, repo, &name, &run)
        .map_err(|err| err.to_string())?;
    let fresh = ctx.state().map_err(|err| err.to_string())?;
    if let Some(found) = fresh.tasks.get(task)
        && !found.attempts.is_empty()
        && matches!(
            found.status,
            TaskStatus::Working | TaskStatus::Reported | TaskStatus::Passed
        )
    {
        return Ok(format!("{task} was already started by another pass"));
    }
    crate::cmd::agent::start_for_tick(ctx, home, task, &lock)
}

/// The run id and the briefs directory of `repo`, as a tab-closing closure needs
/// them.
///
/// A tab record lives at `<briefs>/<run>/<task>-a<n>.tab`, so closing one needs
/// both halves of its path. A log that names no run is not something either
/// closure can act on — nothing landed, so no tab is owed a close — and it comes
/// back as the reason the closure had nothing to do.
fn run_and_briefs(repo: &Path, home: &Path) -> Result<(String, PathBuf), String> {
    let ctx = Ctx::new(repo.to_path_buf(), Actor::Engine, false, true);
    let run = ctx
        .state()
        .ok()
        .and_then(|state| state.run.map(|run| run.run_id))
        .ok_or_else(|| String::from("the run has not started"))?;
    // Keyed on the repository as well as the run: one service serves several.
    let layout = crate::ctx::resolve_layout(Some(home), repo).map_err(|err| err.to_string())?;
    Ok((run, layout.briefs_dir()))
}

/// Closes the reviewer's tab for one attempt and throws its review copy away.
///
/// The verdict is recorded, so the reviewer's disposable copy of the code (and
/// its build output) goes with its tab, as the verb does. A copy that is gone
/// already is fine; a close the host refuses comes back as the reason.
fn close_reviewer_and_copy(
    host: &dyn Host,
    repo: &Path,
    home: &Path,
    task: &str,
    attempt: u32,
) -> Result<(), String> {
    let (run, briefs) = run_and_briefs(repo, home)?;
    let closed = crate::cmd::review::close_reviewer(host, &briefs, &run, task, attempt)
        .map_err(|err| err.to_string());
    if let Ok(layout) = crate::ctx::resolve_layout(Some(home), repo) {
        let packet = crate::cmd::review::packet_dir(&layout.reviews_root(), &run, task, attempt);
        crate::cmd::review::discard_copy(repo, &packet);
        crate::cmd::review::discard_proof(&packet);
    }
    closed
}

/// How long a change must hold before the coordinator is told, ms.
///
/// It is the settings model's `tasks.news_settle_secs`, whose built-in value is
/// Shepherdr's five seconds. A settings file that cannot be read is not a reason
/// to lose the news, so the built-in applies then.
fn settle_ms(home: &Path, repo: &Path) -> u64 {
    let seconds = shprd_core::settings::Loaded::read(home, Some(repo))
        .map(|loaded| loaded.resolve(None).tasks().news_settle_secs)
        .unwrap_or(shprd_core::settings::NEWS_SETTLE_SECS);
    seconds.saturating_mul(1_000)
}

/// True when the environment asks for a record-only start, in a debug build.
///
/// The same switch `start_for_tick` reads: a pass that records its starts has no
/// tabs to look for, so it reports nothing live rather than asking a host that
/// the test never made.
fn record_only() -> bool {
    #[cfg(debug_assertions)]
    {
        std::env::var_os(crate::cmd::agent::RECORD_ONLY_ENV).is_some_and(|value| value == "1")
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

/// The config in force: the global file, then the repo override.
pub(crate) fn load_config(ctx: &Ctx, home: &Path) -> Result<config::Config, CliError> {
    let global = home.join(".config").join("shprd").join("config.toml");
    let repo = ctx.root.join(".shprd").join("config.toml");
    let base = config::load(Some(&global), Some(&repo))
        .map_err(|err| CliError::other(anyhow!(err).context("loading the shprd config")))?;
    Ok(shprd_server::tick::pass_config(home, &ctx.root, &base).0)
}

/// The forge one pass drives: `gh`, or the script a debug build is pointed at.
///
/// A release binary ignores the variable entirely, so nothing but a real merge
/// can ever be recorded as one.
fn forge(dir: &Path, gh_user: &str) -> Result<Box<dyn Forge + Send + Sync>, CliError> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os(FAKE_FORGE_ENV).filter(|value| !value.is_empty()) {
        eprintln!("warning: using a fake forge ({FAKE_FORGE_ENV}); nothing reaches GitHub");
        return Ok(Box::new(ScriptedForge::new(Path::new(&path))?));
    }
    // One cache per repository, shared with the board's snapshot, so a pass
    // and a page read the same answers and GitHub's budget is spent once.
    Ok(Box::new(CachingForge::new(
        GhForge::new(dir).with_user(gh_user),
        shprd_git::forge_cache::shared_cache(dir),
    )))
}

#[cfg(debug_assertions)]
/// A scripted forge, shared across a pass's threads.
///
/// `FakeForge` keeps its answers in a `RefCell`, which is right for one thread
/// and not for a worker thread; this holds one behind a mutex, and covers the
/// same script file and call journal so a test drives it exactly as it drives
/// the `land` verb's.
#[derive(Debug)]
struct ScriptedForge {
    /// Keeps the temp directory of a fresh script alive for the fixture's tests.
    inner: std::sync::Mutex<shprd_git::forge::FakeForge>,
}

#[cfg(debug_assertions)]
impl ScriptedForge {
    /// Reads `path`, failing when the script cannot be read.
    fn new(path: &Path) -> Result<Self, CliError> {
        // The script is re-read for every pass: a test scripts the forge's
        // answer before each pass, exactly as it does before each `land`.
        let fake = shprd_git::forge::FakeForge::from_script(path)
            .map_err(|err| CliError::other(anyhow!(err).context("reading the scripted forge")))?;
        Ok(Self {
            inner: std::sync::Mutex::new(fake),
        })
    }

    /// Runs `f` against the scripted forge.
    fn with<T>(&self, f: impl FnOnce(&shprd_git::forge::FakeForge) -> T) -> T {
        let guard = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        f(&guard)
    }
}

#[cfg(debug_assertions)]
impl Forge for ScriptedForge {
    fn find_open(
        &self,
        head: &str,
    ) -> Result<Option<shprd_git::forge::Pr>, shprd_git::forge::ForgeError> {
        self.with(|forge| forge.find_open(head))
    }

    fn create(
        &self,
        base: &str,
        head: &str,
        title: &str,
        body_file: &Path,
    ) -> Result<shprd_git::forge::Pr, shprd_git::forge::ForgeError> {
        self.with(|forge| forge.create(base, head, title, body_file))
    }

    fn edit_body(&self, number: u64, body_file: &Path) -> Result<(), shprd_git::forge::ForgeError> {
        self.with(|forge| forge.edit_body(number, body_file))
    }

    fn status(
        &self,
        number: u64,
    ) -> Result<shprd_git::forge::PrStatus, shprd_git::forge::ForgeError> {
        self.with(|forge| forge.status(number))
    }

    fn merge(&self, number: u64, head_sha: &str) -> Result<(), shprd_git::forge::ForgeError> {
        self.with(|forge| forge.merge(number, head_sha))
    }
}

/// Prints the pass: the JSON document when asked, else one line per action.
///
/// `args.once` changes nothing here: one invocation is one pass, and the flag
/// exists so a caller can say so out loud, as `shprd watch --once` does.
fn print_report(ctx: &Ctx, args: &TickArgs, report: &TickReport) {
    let _ = args.once;
    if ctx.json {
        match serde_json::to_string_pretty(report) {
            Ok(text) => println!("{text}"),
            Err(err) => eprintln!("error: serializing the tick report: {err}"),
        }
        return;
    }
    if report.steps.is_empty() && report.news.is_empty() {
        println!("ok nothing to advance");
        return;
    }
    for sent in &report.news {
        for line in &sent.lines {
            println!("ok news {}: {line}", sent.space);
        }
    }
    for step in &report.steps {
        let mark = if step.ok { "ok" } else { "failed" };
        match step.seq {
            Some(seq) => println!(
                "{mark} {} {} seq={seq}: {}",
                step.action, step.task, step.detail
            ),
            None => println!("{mark} {} {}: {}", step.action, step.task, step.detail),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shprd_core::event::EventKind;
    use shprd_mux::fake::FakeMux;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "shprd test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "shprd test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap_or_else(|err| panic!("git {args:?}: {err}"));
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    /// The close-reviewer closure's verdict-time cleanup: the review copy, with
    /// the build output the reviewer left in it, is gone once the close ran.
    #[test]
    fn closing_a_reviewer_removes_its_review_copy_and_build_output() {
        let repo = tempfile::TempDir::new().unwrap_or_else(|err| panic!("{err}"));
        let home = tempfile::TempDir::new().unwrap_or_else(|err| panic!("{err}"));
        let root = repo.path();
        git(root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("README.md"), "shprd test\n").unwrap_or_default();
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "first"]);
        let ctx = Ctx::new(root.to_path_buf(), Actor::Human, false, true);
        ctx.commit(EventKind::RunStarted {
            run_id: "t1".to_string(),
            repo: root.display().to_string(),
            base_branch: "main".to_string(),
            integration_branch: "main".to_string(),
        })
        .unwrap_or_else(|err| panic!("{err}"));

        let layout = crate::ctx::resolve_layout(Some(home.path()), root)
            .unwrap_or_else(|err| panic!("{err}"));
        let packet = crate::cmd::review::packet_dir(&layout.reviews_root(), "t1", "T1", 1);
        std::fs::create_dir_all(&packet).unwrap_or_default();
        let copy = crate::cmd::review::make_copy(root, &packet, "HEAD")
            .unwrap_or_else(|err| panic!("{err}"));
        // What a reviewer's build leaves behind.
        let build = copy.join("target").join("debug");
        std::fs::create_dir_all(&build).unwrap_or_default();
        std::fs::write(build.join("artifact"), "built").unwrap_or_default();
        assert!(build.join("artifact").is_file());
        // The proof copies and the small files the board reads.
        std::fs::create_dir_all(packet.join("proof")).unwrap_or_default();
        std::fs::write(packet.join("proof").join("0-shot.png"), "png").unwrap_or_default();
        std::fs::write(packet.join("findings.json"), "[]").unwrap_or_default();

        close_reviewer_and_copy(&FakeMux::default(), root, home.path(), "T1", 1)
            .unwrap_or_else(|err| panic!("{err}"));

        assert!(!build.exists(), "the build output is deleted");
        assert!(!copy.exists(), "the review copy is deleted");
        assert!(
            !packet.join("proof").exists(),
            "the proof copies are deleted"
        );
        assert!(packet.join("findings.json").is_file(), "findings stay");
        let listed = shprd_git::git::Git::new(root)
            .run(&["worktree", "list"])
            .unwrap_or_default();
        assert!(!listed.contains("worktree"), "{listed}");
    }
}
