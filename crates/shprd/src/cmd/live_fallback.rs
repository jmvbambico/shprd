//! The fallback ladder's live host: what a transcript says, and the two
//! effects the ladder may have.
//!
//! The ladder itself is pure (`shprd_watch::fallback`); this is the binary's
//! side of it, the only place that reads a CLI's record, probes a sign-in,
//! types into a pane or starts a backup. `shprd tick` and `shprd serve` hand it
//! to the service's tick as a [`FallbackSource`].
//!
//! Two facts are deliberately quiet:
//!
//! - a record that cannot be found or read is not a cut, so the ladder leaves
//!   that agent alone (`records::locate`'s rule);
//! - the sign-in check is cached for fifteen minutes, as Shepherdr's
//!   `cli-check.json` is (`takeover.py:14-96`), because a probe is a process
//!   launch and a pass runs every fifteen seconds. A check in which a probe
//!   timed out is kept for thirty seconds only: one slow probe under load must
//!   not remove a program for fifteen minutes. A probe that could not answer leaves its
//!   program eligible but unverified, and a program whose probe needs a model
//!   (pi) is probed once per worker line, with that line's model.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use shprd_agents::detect::{self, SignIn};
use shprd_core::event::Actor;
use shprd_core::log::{Clock, SystemClock};
use shprd_core::state::{RunState, Task, TaskStatus};
use shprd_watch::fallback::{AgentFacts, Handover, Role};
use shprd_watch::records;

use crate::cmd::handoff::{HandoffRequest, handoff};
use crate::cmd::{review, spawn};
use crate::ctx::Ctx;

/// How long a sign-in check is reused, as Shepherdr's `CHECK_EVERY`
/// (`takeover.py:23`).
const CHECK_EVERY_MS: u64 = 15 * 60_000;

/// How long a check in which a probe timed out is kept: long enough that one
/// ladder pass (which asks for sign-ins and then for installs) probes once,
/// short enough that the next pass asks again.
const TIMED_OUT_CHECK_MS: u64 = 30_000;

/// The programs this machine can run, and which are signed in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Check {
    /// When the check ran, in epoch milliseconds.
    at_ms: u64,
    /// The worker lines it probed, for a program whose probe needs a model.
    lines: BTreeSet<String>,
    /// Programs with a binary on `PATH`.
    installed: BTreeSet<String>,
    /// Programs (or `program/model` lines) whose probe answered `SignedIn`.
    signed_in: BTreeSet<String>,
    /// Programs (or lines) whose probe could not answer: eligible, unverified.
    unverified: BTreeSet<String>,
    /// Whether a probe timed out, which keeps the check out of the cache.
    timed_out: bool,
}

impl Check {
    /// Files one probe's answer under `key` (a program or a whole line).
    fn note(&mut self, key: String, signin: &SignIn) {
        self.timed_out |= signin.timed_out();
        if *signin == SignIn::SignedIn {
            self.signed_in.insert(key);
        } else if signin.eligible() {
            self.unverified.insert(key);
        }
    }
}

/// The live fallback host for one repository.
pub struct LiveFallback {
    /// The repository whose run is advanced.
    repo: PathBuf,
    /// The home shprd's own files live under.
    home: PathBuf,
    /// The multiplexer the task's tabs live in.
    mux: Arc<dyn shprd_mux::Host>,
    /// The last sign-in check, kept across passes.
    check: Mutex<Option<Check>>,
}

impl LiveFallback {
    /// A host over one repository and its home. The run is resolved on each
    /// call, so a run started after the service began is the one served.
    pub fn new(repo: &Path, home: &Path) -> Self {
        Self {
            repo: repo.to_path_buf(),
            home: home.to_path_buf(),
            mux: Arc::new(spawn::real_mux()),
            check: Mutex::new(None),
        }
    }

    /// The id of the repository's current run, read now; `None` before one starts.
    fn current_run(&self) -> Option<String> {
        Ctx::new(self.repo.clone(), Actor::Engine, false, true)
            .state()
            .ok()
            .and_then(|state| state.run.map(|run| run.run_id))
    }

    /// The directory briefs and tab records are written under.
    ///
    /// Keyed on the repository as well as the run, like the spawn that wrote
    /// them: one service serves several repositories.
    fn briefs(&self) -> PathBuf {
        shprd_git::worktree::Layout::from_settings(&self.home, &self.repo).briefs_dir()
    }

    /// The pane a task's worker or reviewer runs in, when its record names one
    /// and the host still knows the tab.
    fn pane(
        &self,
        run: &str,
        tabs: &[shprd_mux::Tab],
        task: &str,
        attempt: u32,
        review: bool,
    ) -> Option<shprd_mux::PaneId> {
        let record = self.tab_record(run, task, attempt, review);
        let wanted = std::fs::read_to_string(record).ok()?;
        let wanted = wanted.trim();
        tabs.iter()
            .find(|tab| tab.id.as_str() == wanted)
            .map(|tab| tab.root_pane.clone())
    }

    /// The tab record of a task attempt's worker or reviewer.
    fn tab_record(&self, run: &str, task: &str, attempt: u32, review: bool) -> PathBuf {
        if review {
            self.briefs()
                .join(run)
                .join(format!("{task}-a{attempt}{}", spawn::REVIEW_TAB_SUFFIX))
        } else {
            spawn::tab_path(&self.briefs(), run, task, attempt)
        }
    }

    /// When the agent a tab record names was started, in epoch milliseconds:
    /// the record is written when the agent is (a hand-off writes it again).
    ///
    /// A cut older than this belongs to an earlier session in the same
    /// directory, not to this agent.
    fn started_ms(&self, run: &str, task: &str, attempt: u32, review: bool) -> Option<u64> {
        let modified = std::fs::metadata(self.tab_record(run, task, attempt, review))
            .and_then(|meta| meta.modified())
            .ok()?;
        let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
        u64::try_from(since.as_millis()).ok()
    }

    /// Every tab the host has, across every space, when it can say.
    ///
    /// Agents are headless or tabs of the repository's space, so there is no
    /// single space to list: the handles this seam looks for are named by the
    /// records a spawn and a review wrote, and the answer is one flat list of
    /// every tab and headless agent. A host that cannot list contributes
    /// nothing rather than failing the fact.
    fn tabs(&self) -> Result<Vec<shprd_mux::Tab>, shprd_mux::MuxError> {
        spawn::all_handles(&*self.mux)
    }

    /// What a backup needs to know about the work so far.
    fn handover(&self, task: &Task, worktree: &Path, branch: &str) -> Handover {
        let git = shprd_git::git::Git::new(worktree);
        Handover {
            title: task.title.clone(),
            where_: worktree.display().to_string(),
            branch: Some(branch.to_string()),
            commits: git
                .run(&["log", "--oneline", "-20"])
                .unwrap_or_default()
                .trim()
                .to_string(),
            changes: git
                .run(&["status", "--short"])
                .unwrap_or_default()
                .trim()
                .to_string(),
            chat_tail: records::chat_tail(&task_agent(task), &self.home, worktree)
                .unwrap_or_default(),
        }
    }

    /// This machine's installed and signed-in programs, checked at most every
    /// fifteen minutes, with `lines` (the worker's program lines) probed for a
    /// program whose sign-in depends on the model.
    fn check(&self, lines: &[String]) -> Check {
        let mut guard = match self.check.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(check) = guard.as_ref()
            && SystemClock.now_ms().saturating_sub(check.at_ms)
                < if check.timed_out {
                    TIMED_OUT_CHECK_MS
                } else {
                    CHECK_EVERY_MS
                }
            && lines.iter().all(|line| check.lines.contains(line))
        {
            return check.clone();
        }
        let specs = crate::cmd::roster::resolve_data_dir()
            .harness_specs()
            .unwrap_or_default();
        let path_env = std::env::var("PATH").unwrap_or_default();
        let env: Vec<(String, Option<String>)> = std::env::vars()
            .map(|(key, value)| (key, Some(value)))
            .collect();
        let check = probe_all(&specs, &path_env, &env, lines);
        // A check holding a timeout is kept for this pass only
        // (`TIMED_OUT_CHECK_MS`): the next pass asks again instead of
        // excluding the program for fifteen minutes on one slow probe.
        *guard = Some(check.clone());
        check
    }
}

/// Runs every program's sign-in probe once, and a model-dependent probe once
/// per worker line that names a model.
fn probe_all(
    specs: &[shprd_agents::spec::HarnessSpec],
    path_env: &str,
    env: &[(String, Option<String>)],
    lines: &[String],
) -> Check {
    let mut check = Check {
        at_ms: SystemClock.now_ms(),
        lines: lines.iter().cloned().collect(),
        ..Check::default()
    };
    for found in detect::detect_all(specs, path_env, env, &BTreeMap::new()) {
        if found.binary.is_none() {
            continue;
        }
        check.installed.insert(found.id.clone());
        check.note(found.id, &found.signin);
    }
    for line in lines {
        let (program, model) = (
            shprd_watch::fallback::program_of(line),
            shprd_watch::fallback::model_of(line),
        );
        let Some(model) = model else {
            continue;
        };
        let Some(spec) = specs.iter().find(|spec| spec.id == program) else {
            continue;
        };
        let needs_model = spec
            .detect
            .signin_args
            .as_ref()
            .is_some_and(|args| args.iter().any(|arg| arg.contains("{model}")));
        if !needs_model || !check.installed.contains(program) {
            continue;
        }
        let found = detect::detect(spec, path_env, env, Some(model));
        check.note(line.clone(), &found.signin);
    }
    check
}

/// The program a task's latest attempt runs, or its first worker.
fn task_agent(task: &Task) -> String {
    task.latest_attempt()
        .map(|attempt| attempt.agent.clone())
        .unwrap_or_else(|| String::from("claude"))
}

impl shprd_server::FallbackSource for LiveFallback {
    fn agents(&self, state: &RunState) -> Vec<AgentFacts> {
        // A host that cannot be asked has no facts to give this pass.
        let Ok(tabs) = self.tabs() else {
            return Vec::new();
        };
        if tabs.is_empty() {
            return Vec::new();
        }
        let Some(run) = state.run.as_ref().map(|run| run.run_id.clone()) else {
            return Vec::new();
        };
        let run = run.as_str();
        let mut facts = Vec::new();
        for task in state.tasks.values() {
            if task.status != TaskStatus::Working {
                continue;
            }
            let Some(attempt) = task.latest_attempt() else {
                continue;
            };
            if let Some(pane) = self.pane(run, &tabs, &task.id, attempt.n, false) {
                let worktree = PathBuf::from(&attempt.worktree);
                let cut = records::locate::cut_since(
                    &attempt.agent,
                    &self.home,
                    &worktree,
                    self.started_ms(run, &task.id, attempt.n, false),
                );
                // The handover reads git and the whole transcript, so it is
                // only built for the one case that could need it.
                let handover = if cut.is_some() {
                    self.handover(task, &worktree, &attempt.branch)
                } else {
                    Handover::default()
                };
                facts.push(AgentFacts {
                    task: task.id.clone(),
                    attempt: attempt.n,
                    agent: attempt.agent.clone(),
                    model: attempt.model.clone(),
                    role: Role::Worker,
                    working: matches!(
                        self.mux.agent_state(&pane),
                        Ok(shprd_mux::AgentState::Working)
                    ),
                    cut,
                    handover,
                });
            }
            // A reviewer's own cut is never retried, but it is still a fact
            // the planner gets: that is what makes "never a reviewer" a rule
            // of the ladder rather than a hope about what this host reports.
            let Some(review) = attempt.reviews.last() else {
                continue;
            };
            let Some(pane) = self.pane(run, &tabs, &task.id, attempt.n, true) else {
                continue;
            };
            let reviews =
                shprd_git::worktree::Layout::from_settings(&self.home, &self.repo).reviews_root();
            let packet = review::packet_dir(&reviews, run, &task.id, attempt.n);
            facts.push(AgentFacts {
                task: task.id.clone(),
                attempt: attempt.n,
                agent: shprd_watch::fallback::program_of(&review.reviewer).to_string(),
                model: shprd_watch::fallback::model_of(&review.reviewer).map(str::to_string),
                role: Role::Reviewer,
                working: matches!(
                    self.mux.agent_state(&pane),
                    Ok(shprd_mux::AgentState::Working)
                ),
                cut: records::locate::cut_since(
                    shprd_watch::fallback::program_of(&review.reviewer),
                    &self.home,
                    &packet,
                    self.started_ms(run, &task.id, attempt.n, true),
                ),
                handover: Handover::default(),
            });
        }
        facts
    }

    fn installed(&self) -> BTreeSet<String> {
        self.check(&[]).installed
    }

    fn sign_ins(&self, lines: &[String]) -> shprd_watch::fallback::SignIns {
        let check = self.check(lines);
        shprd_watch::fallback::SignIns {
            signed_in: check.signed_in,
            unverified: check.unverified,
        }
    }

    fn nudge(&self, task: &str, agent: &str, text: &str) -> Result<String, String> {
        let tabs = self
            .tabs()
            .map_err(|err| format!("the host could not be asked: {err}"))?;
        if tabs.is_empty() {
            return Err(format!("no space for {}", self.repo.display()));
        }
        let run = self
            .current_run()
            .ok_or_else(|| String::from("the run has not started"))?;
        let record = spawn::latest_tab_record(&self.briefs(), &run, task)
            .ok_or_else(|| format!("no tab record for {task}"))?;
        let wanted = std::fs::read_to_string(record).map_err(|err| err.to_string())?;
        let wanted = wanted.trim();
        let tab = tabs
            .iter()
            .find(|tab| tab.id.as_str() == wanted)
            .ok_or_else(|| format!("{task}'s tab is gone"))?;
        self.mux
            .write(&tab.root_pane, text, true)
            .map_err(|err| err.to_string())?;
        Ok(format!("told {agent} to carry on"))
    }

    fn backup(
        &self,
        task: &str,
        attempt: u32,
        from: &str,
        to: &str,
        brief: &str,
    ) -> Result<String, String> {
        let ctx = Ctx::new(self.repo.clone(), Actor::Engine, false, false)
            .with_home(Some(self.home.clone()));
        let env = spawn::build_env(&ctx, Some(&self.home)).map_err(|err| err.to_string())?;
        let request = HandoffRequest {
            task: task.to_string(),
            reason: format!("the provider cut {from}'s turn off"),
            to: Some(to.to_string()),
            role: Some(spawn::TAKEOVER_ROLE.to_string()),
            same_worker: false,
            opening: Some(brief.to_string()),
        };
        let report = handoff(self.mux.as_ref(), &env, &request).map_err(|err| err.to_string())?;
        if report.attempt != attempt {
            return Err(format!(
                "{to} took over attempt {}, not {attempt}",
                report.attempt
            ));
        }
        Ok(format!(
            "{to} took over {task} in {}",
            report.brief.display()
        ))
    }
}
