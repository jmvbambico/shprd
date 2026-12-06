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
use shprd_agents::transcript::Roots;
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

/// How long a check in which a probe timed out is kept after `n` timed-out
/// checks in a row: 30 s, then 1, 2 and 5 minutes, so a loaded machine is not
/// asked ten CLI starts every half minute for as long as the load lasts.
fn timed_out_life_ms(n: u32) -> u64 {
    match n {
        0 | 1 => TIMED_OUT_CHECK_MS,
        2 => 60_000,
        3 => 120_000,
        _ => 300_000,
    }
}

use shprd_watch::fallback::COORDINATOR_TASK;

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
    /// Programs (or lines) whose probe proved them signed out.
    signed_out: BTreeSet<String>,
    /// The programs (or lines) whose probe timed out: the only ones a re-run
    /// asks again.
    timed_out_keys: BTreeSet<String>,
    /// Whether a probe timed out, which keeps the check out of the cache.
    timed_out: bool,
    /// How many checks in a row held a timeout, for the back-off.
    timeouts_in_a_row: u32,
}

impl Check {
    /// Files one probe's answer under `key` (a program or a whole line).
    fn note(&mut self, key: String, signin: &SignIn) {
        if signin.timed_out() {
            self.timed_out = true;
            self.timed_out_keys.insert(key.clone());
        }
        if *signin == SignIn::SignedIn {
            self.signed_in.insert(key);
        } else if signin.eligible() {
            self.unverified.insert(key);
        } else {
            // Proven signed out: filed so that it beats a program-level
            // "unverified" (pi's probe always answers "needs a model").
            self.signed_out.insert(key);
        }
    }

    /// This check with the answers of `keys` forgotten, for a re-run that asks
    /// only about those.
    fn without(&self, keys: &BTreeSet<String>) -> Check {
        let mut kept = self.clone();
        for key in keys {
            kept.signed_in.remove(key);
            kept.unverified.remove(key);
            kept.signed_out.remove(key);
        }
        kept.timed_out_keys.clear();
        kept.timed_out = false;
        kept
    }
}

/// The live fallback host for one repository.
pub struct LiveFallback {
    /// The repository whose run is advanced.
    repo: PathBuf,
    /// The home shprd's own files live under.
    home: PathBuf,
    /// The roots the agent CLIs write their records under: their own `HOME`,
    /// `XDG_DATA_HOME`, `CLAUDE_CONFIG_DIR` and `CODEX_HOME`, which are not the
    /// engine's home (NA10).
    roots: Roots,
    /// The multiplexer the task's tabs live in.
    mux: Arc<dyn shprd_mux::Host>,
    /// The last sign-in check, kept across passes.
    check: Mutex<Option<Check>>,
}

impl LiveFallback {
    /// A host over one repository and its home. The run is resolved on each
    /// call, so a run started after the service began is the one served.
    pub fn new(repo: &Path, home: &Path, roots: Roots) -> Self {
        Self {
            repo: repo.to_path_buf(),
            home: home.to_path_buf(),
            roots,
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

    /// The coordinator's own fact: the cut its record ends on, when it does.
    ///
    /// The coordinator runs in the repository's own folder, and which program
    /// it runs is not recorded where the ladder can see it, so the program
    /// whose record there is newest is the coordinator's. Its record can be
    /// large (112 MB seen), which is why the incremental cut reader is used.
    fn coordinator_fact(&self) -> Option<AgentFacts> {
        let (program, cut) = self.coordinator_cut()?;
        Some(AgentFacts {
            task: COORDINATOR_TASK.to_string(),
            attempt: 0,
            agent: program,
            model: None,
            role: Role::Coordinator,
            working: false,
            cut: Some(cut),
            handover: Handover::default(),
        })
    }

    /// The program and the cut of the coordinator's newest record, if it ends
    /// on one.
    fn coordinator_cut(&self) -> Option<(String, records::Cut)> {
        let who = running_coordinator(&*self.mux, &self.home, &self.repo);
        coordinator_cut_in(&self.roots, &self.repo, who.as_ref())
    }

    /// Types the carry-on line into the coordinator's pane.
    fn nudge_coordinator(&self, agent: &str, text: &str) -> Result<String, String> {
        let state = Ctx::new(self.repo.clone(), Actor::Engine, false, true)
            .state()
            .map_err(|err| err.to_string())?;
        let repo_name = spawn::repo_name(&self.repo).map_err(|err| err.to_string())?;
        let space = spawn::repo_space_name(&repo_name);
        let pane = spawn::coordinator_pane_for(&*self.mux, &self.home, &self.repo, &state, &space)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| String::from("the coordinator has no pane to write to"))?;
        self.mux
            .write(&pane, &shprd_watch::records::from_shprd(text), true)
            .map_err(|err| err.to_string())?;
        Ok(format!("told the coordinator ({agent}) to carry on"))
    }

    /// What a backup needs to know about the work so far.
    fn handover_of(&self, task: &Task, worktree: &Path, branch: &str) -> Handover {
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
            chat_tail: records::chat_tail(&task_agent(task), &self.roots, worktree)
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
        let now = SystemClock.now_ms();
        let previous = guard.clone();
        if let Some(check) = previous.as_ref()
            && now.saturating_sub(check.at_ms)
                < if check.timed_out {
                    timed_out_life_ms(check.timeouts_in_a_row)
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
        let mut check = probe_all(&specs, &path_env, &env, lines, previous.as_ref());
        check.timeouts_in_a_row = match (&previous, check.timed_out) {
            (Some(before), true) => before.timeouts_in_a_row.saturating_add(1),
            (None, true) => 1,
            (_, false) => 0,
        };
        // A check holding a timeout is kept for a short, growing while
        // (`timed_out_life_ms`): the next pass asks again instead of excluding
        // the program for fifteen minutes on one slow probe, and a machine that
        // stays loaded is not asked every thirty seconds.
        *guard = Some(check.clone());
        check
    }
}

/// Runs every program's sign-in probe once, and a model-dependent probe once
/// per worker line that names a model, the lines in parallel.
///
/// After a check in which probes timed out, `previous` is kept and only the
/// programs and lines that timed out are asked again, when the lines asked
/// about are the same.
fn probe_all(
    specs: &[shprd_agents::spec::HarnessSpec],
    path_env: &str,
    env: &[(String, Option<String>)],
    lines: &[String],
    previous: Option<&Check>,
) -> Check {
    let retry: Option<&BTreeSet<String>> = previous
        .filter(|before| before.timed_out && lines.iter().all(|line| before.lines.contains(line)))
        .map(|before| &before.timed_out_keys);
    let mut check = match (previous, retry) {
        (Some(before), Some(keys)) => before.without(keys),
        _ => Check::default(),
    };
    check.at_ms = SystemClock.now_ms();
    check.lines = lines.iter().cloned().collect();
    let asked = |key: &str| retry.is_none_or(|keys| keys.contains(key));
    let programs: Vec<_> = specs
        .iter()
        .filter(|spec| asked(&spec.id))
        .cloned()
        .collect();
    for found in detect::detect_all(&programs, path_env, env, &BTreeMap::new()) {
        if found.binary.is_none() {
            continue;
        }
        check.installed.insert(found.id.clone());
        check.note(found.id, &found.signin);
    }
    let probes: Vec<(&String, &str, &str, &shprd_agents::spec::HarnessSpec)> = lines
        .iter()
        .filter(|line| asked(line))
        .filter_map(|line| {
            let program = shprd_watch::fallback::program_of(line);
            let model = shprd_watch::fallback::model_of(line)?;
            let spec = specs.iter().find(|spec| spec.id == program)?;
            let needs_model = spec
                .detect
                .signin_args
                .as_ref()
                .is_some_and(|args| args.iter().any(|arg| arg.contains("{model}")));
            (needs_model && check.installed.contains(program))
                .then_some((line, program, model, spec))
        })
        .collect();
    // One CLI start per pi line, side by side rather than one after another.
    let answers: Vec<(String, SignIn)> = std::thread::scope(|scope| {
        let handles: Vec<_> = probes
            .iter()
            .map(|(line, _, model, spec)| {
                scope.spawn(move || {
                    (
                        (*line).clone(),
                        detect::detect(spec, path_env, env, Some(model)).signin,
                    )
                })
            })
            .collect();
        handles
            .into_iter()
            .zip(&probes)
            .map(|(handle, (line, ..))| {
                handle.join().unwrap_or_else(|_| {
                    (
                        (*line).clone(),
                        SignIn::Unknown(String::from("the probe crashed")),
                    )
                })
            })
            .collect()
    });
    for (line, signin) in answers {
        check.note(line, &signin);
    }
    check
}

/// The coordinator running in `repo`'s space, as the host and the recorded
/// pane say: its program and when its terminal started.
pub(crate) fn running_coordinator(
    mux: &dyn shprd_mux::Host,
    home: &Path,
    repo: &Path,
) -> Option<spawn::FoundCoordinator> {
    let name = spawn::repo_name(repo).ok()?;
    let space = shprd_mux::find_marked_space(mux, &spawn::repo_space_name(&name)).ok()??;
    spawn::find_coordinator(home, repo, mux, &space)
}

/// The program and the cut the coordinator's own record ends on, if it ends on
/// one.
///
/// `who` is the running coordinator. Its program names the record to read, and
/// the start of its terminal ties the record to its own session: the earliest
/// one that began after the terminal did. A cut that ended an earlier session,
/// and a later record in the same folder (another Claude session the person
/// opened there), are not read as the coordinator's. With no coordinator
/// found there is no record to read: nothing is nudged or held for one.
pub(crate) fn coordinator_cut_in(
    roots: &Roots,
    repo: &Path,
    who: Option<&spawn::FoundCoordinator>,
) -> Option<(String, records::Cut)> {
    let who = who?;
    let program = if who.program.is_empty() {
        // A record that names no program: the program whose record there was
        // written last.
        let mut newest: Option<(std::time::SystemTime, &str)> = None;
        for program in ["claude", "codex"] {
            let Some(record) = records::locate::newest_record(program, roots, repo) else {
                continue;
            };
            let Ok(at) = std::fs::metadata(&record).and_then(|meta| meta.modified()) else {
                continue;
            };
            if newest.is_none_or(|(kept, _)| at > kept) {
                newest = Some((at, program));
            }
        }
        newest?.1.to_string()
    } else {
        who.program.clone()
    };
    let cut = records::locate::cut_of_session(&program, roots, repo, who.started_ms)?;
    Some((program, cut))
}

/// The program a task's latest attempt runs, or its first worker.
fn task_agent(task: &Task) -> String {
    task.latest_attempt()
        .map(|attempt| attempt.agent.clone())
        .unwrap_or_else(|| String::from("claude"))
}

impl shprd_server::FallbackSource for LiveFallback {
    fn agents(&self, state: &RunState) -> Vec<AgentFacts> {
        // The coordinator is on the ladder too (NA16): its record is read like a
        // worker's, whatever the host says about the tabs.
        let mut facts: Vec<AgentFacts> = self.coordinator_fact().into_iter().collect();
        // A host that cannot be asked has no facts to give this pass.
        let Ok(tabs) = self.tabs() else {
            return facts;
        };
        if tabs.is_empty() {
            return facts;
        }
        let Some(run) = state.run.as_ref().map(|run| run.run_id.clone()) else {
            return facts;
        };
        let run = run.as_str();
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
                    &self.roots,
                    &worktree,
                    self.started_ms(run, &task.id, attempt.n, false),
                );
                // The handover reads git and the whole transcript and is used
                // once, by a backup: it is built then ([`Self::handover_for`]),
                // not on every pass a cut stands (NA18).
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
                    handover: Handover::default(),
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
                    &self.roots,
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
            signed_out: check.signed_out,
        }
    }

    fn handover(&self, state: &RunState, task: &str) -> Handover {
        let Some(task) = state.tasks.get(task) else {
            return Handover::default();
        };
        let Some(attempt) = task.latest_attempt() else {
            return Handover::default();
        };
        self.handover_of(task, &PathBuf::from(&attempt.worktree), &attempt.branch)
    }

    fn nudge(&self, task: &str, agent: &str, text: &str) -> Result<String, String> {
        if task == COORDINATOR_TASK {
            return self.nudge_coordinator(agent, text);
        }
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
            .write(
                &tab.root_pane,
                &shprd_watch::records::from_shprd(text),
                true,
            )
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// NA19: the life of a check holding a timeout grows with each timed-out
    /// check in a row, and stops at five minutes.
    #[test]
    fn a_timed_out_check_backs_off() {
        let lives: Vec<u64> = (1..=6).map(timed_out_life_ms).collect();
        assert_eq!(lives, [30_000, 60_000, 120_000, 300_000, 300_000, 300_000]);
    }

    /// NA13: a line proven signed out is filed apart from "unverified", and a
    /// timed-out probe is remembered as the one to ask again.
    #[test]
    fn a_probe_is_filed_by_what_it_proved() {
        let mut check = Check::default();
        check.note(
            String::from("pi"),
            &SignIn::Unknown(String::from("needs a model")),
        );
        check.note(String::from("pi/nokey/m"), &SignIn::SignedOut);
        check.note(String::from("codex"), &SignIn::SignedIn);
        check.note(
            String::from("claude"),
            &SignIn::Unknown(format!("{}: slow", detect::TIMED_OUT)),
        );
        assert!(check.unverified.contains("pi"));
        assert!(check.signed_out.contains("pi/nokey/m"));
        assert!(check.signed_in.contains("codex"));
        assert!(check.timed_out);
        assert_eq!(
            check.timed_out_keys,
            BTreeSet::from([String::from("claude")])
        );
        // A re-run keeps what answered and forgets only the timed-out key.
        let kept = check.without(&check.timed_out_keys);
        assert!(kept.signed_in.contains("codex") && !kept.timed_out);
        assert!(kept.signed_out.contains("pi/nokey/m"));
    }

    fn coordinator(program: &str, started_ms: Option<u64>) -> spawn::FoundCoordinator {
        spawn::FoundCoordinator {
            pane: shprd_mux::PaneId::new("p1"),
            program: program.to_string(),
            started_ms,
        }
    }

    /// MA10: a newer record in the folder whose cut ended an earlier session
    /// (before the coordinator's terminal started) is not the coordinator's:
    /// nothing is nudged and the news is not held.
    #[test]
    fn a_cut_older_than_the_coordinators_start_is_not_its_own() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let cwd = std::fs::canonicalize(repo.path()).unwrap();
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
            &cwd,
        );
        let dir = home.path().join(".claude").join("projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let line = r#"{"timestamp":"2026-12-02T06:30:00Z","type":"assistant","uuid":"u1","isApiErrorMessage":true,"error":"rate_limit","message":{"content":[{"type":"text","text":"You've hit your 5-hour limit \u00b7 resets 1:30am (Asia/Saigon)"}]}}"#;
        std::fs::write(dir.join("other.jsonl"), line).unwrap();
        let roots = Roots::at(home.path());
        let cut_at = coordinator("claude", None);
        let (_, cut) = coordinator_cut_in(&roots, &cwd, Some(&cut_at)).expect("a cut");
        let started = coordinator("claude", Some(cut.at_ms + 1));
        assert!(coordinator_cut_in(&roots, &cwd, Some(&started)).is_none());
        let before_reset = cut.resets_at_ms.unwrap() - 1;
        assert!(
            crate::cmd::live_news::held_by_limit(&roots, &cwd, Some(&started), before_reset)
                .is_none()
        );
        // No coordinator found: no record is read at all.
        assert!(coordinator_cut_in(&roots, &cwd, None).is_none());
    }

    /// MA10: a later, unrelated session in the same folder is not read as the
    /// coordinator's, even though its record is the newest and carries a cut.
    #[test]
    fn a_later_session_in_the_folder_is_not_the_coordinators() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let cwd = std::fs::canonicalize(repo.path()).unwrap();
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
            &cwd,
        );
        let dir = home.path().join(".claude").join("projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let hello = |at: &str| {
            format!(
                r#"{{"timestamp":"{at}","type":"user","uuid":"h","message":{{"content":"hi"}}}}"#
            )
        };
        let cut = |at: &str| {
            format!(
                r#"{{"timestamp":"{at}","type":"assistant","uuid":"c","isApiErrorMessage":true,"error":"rate_limit","message":{{"content":[{{"type":"text","text":"You've hit your 5-hour limit \u00b7 resets 1:30am (Asia/Saigon)"}}]}}}}"#
            )
        };
        // The coordinator's session: began 06:00, healthy.
        std::fs::write(dir.join("mine.jsonl"), hello("2026-12-02T06:00:05Z") + "\n").unwrap();
        // A later session the person opened at 07:00, written last, cut.
        std::fs::write(
            dir.join("later.jsonl"),
            hello("2026-12-02T07:00:00Z") + "\n" + &cut("2026-12-02T07:05:00Z"),
        )
        .unwrap();
        // Modified times set outright: write order and the file system's clock
        // resolution decide nothing, so "newest" is the later session on any host.
        let set_mtime = |name: &str, secs: u64| {
            std::fs::OpenOptions::new()
                .write(true)
                .open(dir.join(name))
                .unwrap()
                .set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000 + secs),
                )
                .unwrap();
        };
        set_mtime("mine.jsonl", 0);
        set_mtime("later.jsonl", 100);
        let roots = Roots::at(home.path());
        let started_ms = 1_796_191_200_000; // 2026-12-02T06:00:00Z
        let who = coordinator("claude", Some(started_ms));
        assert!(coordinator_cut_in(&roots, &cwd, Some(&who)).is_none());
        // Without a start time the newest record is all there is to go on.
        let blind = coordinator("claude", None);
        assert!(coordinator_cut_in(&roots, &cwd, Some(&blind)).is_some());
    }

    /// NA16: the coordinator's record is read from the repository's own
    /// folder, under the roots the CLI wrote to.
    #[test]
    fn the_coordinators_cut_is_read_from_its_record() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let cwd = std::fs::canonicalize(repo.path()).unwrap();
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
            &cwd,
        );
        let dir = home.path().join(".claude").join("projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let line = r#"{"timestamp":"2026-12-02T06:30:00Z","type":"assistant","uuid":"u1","isApiErrorMessage":true,"error":"rate_limit","message":{"content":[{"type":"text","text":"You've hit your 5-hour limit \u00b7 resets 1:30am (Asia/Saigon)"}]}}"#;
        std::fs::write(dir.join("s.jsonl"), line).unwrap();
        let roots = Roots::at(home.path());
        let who = coordinator("claude", None);
        let (program, cut) = coordinator_cut_in(&roots, &cwd, Some(&who)).expect("a cut");
        assert_eq!(program, "claude");
        assert_eq!(cut.kind, records::ErrorKind::Quota);
        // The news waits while the coordinator is held at its limit.
        let before_reset = cut.resets_at_ms.unwrap() - 1;
        assert!(
            crate::cmd::live_news::held_by_limit(&roots, &cwd, Some(&who), before_reset).is_some()
        );
        let after_reset = cut.resets_at_ms.unwrap() + 1;
        assert!(
            crate::cmd::live_news::held_by_limit(&roots, &cwd, Some(&who), after_reset).is_none()
        );
    }
}
