//! The snapshot projector: the fold in, the board's view out.
//!
//! It is a pure function of [`RunState`] and the moment it is read — no I/O, no
//! clock read of its own — so it is tested with a folded log and a timestamp and
//! nothing else. `GET /api/state` folds the log with the same [`RunState::fold`]
//! the CLI uses and hands the result here.

use std::collections::BTreeMap;

use shprd_core::state::RunState;
use shprd_views::status;

use crate::dto::{
    AgentDto, AskDto, AttemptDto, CardKindDto, DerivedStatusDto, FindingDto, GateDto,
    IntegrationPrDto, NeedDto, NeedKindDto, PrStateDto, ReportDto, ReviewDto, RowActionDto, RunDto,
    SnapshotDto, TaskDerivedDto, TaskDto, TaskPrDto, TaskProgressDto,
};

/// What `GET /api/state` answers with when the repository has no run yet.
///
/// A service that starts before `shprd run start` must not look like a run that
/// is merely empty, so the board says what to do instead of drawing nothing.
pub const NO_RUN_HINT: &str = "no tasks yet: say what you want in the chat";

/// Folds a run into the snapshot a client draws, as of `now_ms`.
///
/// The last pass's outcome is not in the log — a pass is the engine's own act,
/// not an event — so [`SnapshotDto::last_tick`] is left to the caller that can
/// read it ([`crate::pass`]). Everything else here is the fold's.
pub fn snapshot(state: &RunState, now_ms: u64) -> SnapshotDto {
    let index = shprd_views::cards::EscalationIndex::new(state);
    SnapshotDto {
        seq: state.last_seq,
        version: None,
        run: state.run.as_ref().map(|run| RunDto {
            id: run.run_id.clone(),
            repo: run.repo.clone(),
            base_branch: run.base_branch.clone(),
            integration_branch: run.integration_branch.clone(),
        }),
        last_tick: None,
        layout_updated: None,
        hint: state.run.is_none().then(|| NO_RUN_HINT.to_string()),
        tasks: state
            .tasks
            .values()
            .map(|task| task_of_indexed(state, &index, task, now_ms))
            .collect(),
        agents: state
            .agents
            .iter()
            .map(|(id, info)| AgentDto {
                id: id.clone(),
                dry: info.dry,
                dry_reason: info.dry_reason.clone(),
                dry_until_ms: info.dry_until_ms,
            })
            .collect(),
        needs: state
            .escalations
            .iter()
            .filter_map(|escalation| {
                shprd_views::cards::card_at_indexed(state, &index, escalation, now_ms).map(|card| {
                    NeedDto {
                        task: escalation.task.clone(),
                        body: card.body,
                        default_action: card.default_action,
                        seq: escalation.seq,
                        kind: CardKindDto::from(card.kind),
                        actions: card.actions.into_iter().map(|action| action.id).collect(),
                        key: card.key,
                        for_you: !shprd_views::cards::is_operational_run_wide(escalation),
                    }
                })
            })
            .collect(),
        asks: open_asks(state, now_ms),
        needs_you: None,
        finished: state.finished,
        paused: state.paused,
        run_end: run_end(state),
        integration_pr: integration_pr(state),
        release_flow: None,
        spaces: Vec::new(),
        live_agents: Vec::new(),
        role_titles: Default::default(),
    }
}

/// How the open run can be ended from the board.
///
/// Close run is offered once every task landed or was dropped and nothing is
/// left to merge; End run names what it would leave, from the same list
/// `shprd run end` checks the person's confirm against, so the two cannot drift.
pub(crate) fn run_end(state: &RunState) -> Option<shprd_api::dto::RunEndDto> {
    use shprd_core::rules;
    state.run.as_ref()?;
    if state.finished {
        return None;
    }
    let leaves = rules::abandonable_tasks(state)
        .into_iter()
        .map(|id| {
            let task = state.tasks.get(&id);
            shprd_api::dto::LeftTaskDto {
                status: task
                    .map_or("unknown", |task| status_word(task.status))
                    .to_string(),
                branch: task
                    .and_then(|task| task.latest_attempt())
                    .map(|attempt| attempt.branch.clone()),
                task: id,
            }
        })
        .collect();
    Some(shprd_api::dto::RunEndDto {
        can_close: rules::unfinished_tasks(state).is_empty() && !rules::unlanded(state),
        close_note: rules::safe_close_note(state),
        leaves,
    })
}

/// A task's status as the End run confirm names it.
fn status_word(status: shprd_core::state::TaskStatus) -> &'static str {
    use shprd_core::state::TaskStatus;
    match status {
        TaskStatus::Queued => "queued",
        TaskStatus::Working => "working",
        TaskStatus::Reported => "reported",
        TaskStatus::Passed => "passed",
        TaskStatus::Failed => "failed",
        TaskStatus::Integrated => "integrated",
        TaskStatus::Dropped => "dropped",
    }
}

/// The integration pull request, once there is one to review: every task has
/// landed or been dropped and at least one landed (a finished run keeps it).
///
/// It is the one thing the person is expected to look at besides a protected-path
/// accept, so a board draws it under "For you".
pub(crate) fn integration_pr(state: &RunState) -> Option<IntegrationPrDto> {
    use shprd_core::state::TaskStatus;
    let run = state.run.as_ref()?;
    let landed = state
        .tasks
        .values()
        .filter(|task| task.status == TaskStatus::Integrated && task.mode.changes_code())
        .count();
    let all_settled = state
        .tasks
        .values()
        .all(|task| matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped));
    (landed > 0 && all_settled).then(|| IntegrationPrDto {
        base: run.base_branch.clone(),
        branch: run.integration_branch.clone(),
        landed: u32::try_from(landed).unwrap_or(u32::MAX),
        url: None,
        head: None,
        summary: integration_summary(state),
    })
}

/// What the integration pull request carries: the tasks that landed, how many
/// were reviewed, and the rules a person overrode along the way.
fn integration_summary(state: &RunState) -> crate::dto::IntegrationSummaryDto {
    use shprd_core::state::TaskStatus;
    let landed = || {
        state
            .tasks
            .values()
            .filter(|task| task.status == TaskStatus::Integrated && task.mode.changes_code())
    };
    crate::dto::IntegrationSummaryDto {
        tasks: landed().map(|task| task.id.to_string()).collect(),
        reviewed: u32::try_from(
            landed()
                .filter(|task| task.attempts.iter().any(|a| !a.reviews.is_empty()))
                .count(),
        )
        .unwrap_or(u32::MAX),
        overrides: u32::try_from(landed().map(|task| task.overrides.len()).sum::<usize>())
            .unwrap_or(u32::MAX),
        checks_passed: false,
    }
}

/// How long a forge answer about the integration pull request is believed.
const PR_LOOK_TTL: std::time::Duration = std::time::Duration::from_secs(20);

/// What the repository and the forge say about the integration pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PrVerdict {
    /// Merged or closed, or the branch has nothing left to merge: no entry.
    Gone,
    /// Still to review, with its forge URL when the forge has one.
    Open {
        /// The forge URL, when it has one.
        url: Option<String>,
        /// The head commit it was checked clean and green at, when known.
        head: Option<String>,
    },
    /// Open, but conflicting or not green: not the person's yet.
    Held,
    /// The forge could not be asked (rate limit, network): neither shown nor
    /// ruled out, so the last answer it gave stands.
    Unknown,
}

/// Whether `branch` carries anything `base` lacks, by git alone; `None` when
/// either side is unknown here.
fn has_unmerged(repo: &std::path::Path, base: &str, branch: &str) -> Option<bool> {
    let git = shprd_git::git::Git::new(repo);
    let first = |names: [String; 2]| names.into_iter().find(|n| git.rev_parse(n).is_ok());
    let base = first([format!("origin/{base}"), base.to_string()])?;
    let branch = first([branch.to_string(), format!("origin/{branch}")])?;
    let count = git
        .run(&["rev-list", "--count", &format!("{base}..{branch}")])
        .ok()?;
    Some(count.trim() != "0")
}

/// Judges the integration pull request: gone once the forge reports it merged or
/// closed, or when the branch has nothing left to merge; otherwise open.
pub(crate) fn judge_integration_pr(
    repo: &std::path::Path,
    base: &str,
    branch: &str,
    release: &shprd_core::settings::Release,
    forge: &dyn shprd_git::forge::Forge,
) -> PrVerdict {
    if has_unmerged(repo, base, branch) == Some(false) {
        return PrVerdict::Gone;
    }
    match forge.newest(branch) {
        Ok(Some(look)) if look.open => {
            // The card is the person's only when the pull request merges
            // cleanly and its checks pass; the head it was checked at rides
            // along so a new head is checked again.
            let url = Some(look.url);
            // Fail closed: a lookup that cannot establish clean and green holds.
            let pr = match forge.find_open(branch) {
                Ok(Some(pr)) => pr,
                Ok(None) => return PrVerdict::Held,
                Err(_) => return PrVerdict::Unknown,
            };
            match crate::release::judge(forge, pr.number, release) {
                Ok(crate::release::Verdict::Ready { head }) => PrVerdict::Open {
                    url,
                    head: Some(head),
                },
                Ok(_) => PrVerdict::Held,
                Err(_) => PrVerdict::Unknown,
            }
        }
        Ok(Some(_)) => PrVerdict::Gone,
        // Fail closed: no forge word is no proof of clean and green.
        Ok(None) => PrVerdict::Held,
        Err(_) => PrVerdict::Unknown,
    }
}

/// The target branch's head here (the remote one when known), or empty when the
/// branch is unknown; part of the verdict cache key.
fn target_head(repo: &std::path::Path, base: &str) -> String {
    let git = shprd_git::git::Git::new(repo);
    [format!("origin/{base}"), base.to_string()]
        .iter()
        .find_map(|n| git.rev_parse(n).ok())
        .unwrap_or_default()
}

/// Settles the snapshot's integration pull request against the repository and
/// the forge (answers are kept for [`PR_LOOK_TTL`]), so a merged or closed pull
/// request never shows and a restart reads the same truth from them.
pub(crate) fn settle_integration_pr(
    snapshot: &mut SnapshotDto,
    repo: &std::path::Path,
    release: &shprd_core::settings::Release,
    forge: &dyn shprd_git::forge::Forge,
) {
    type Key = (std::path::PathBuf, String, String);
    /// What was stored: the verdict, the head it was checked at and whether it
    /// stands in for an answer the forge could not give.
    type Entry = (
        Key,
        std::time::Instant,
        PrVerdict,
        Option<(String, String)>,
        bool,
    );
    /// How long a stand-in answer is served before the forge is asked again.
    const UNKNOWN_TTL: std::time::Duration = std::time::Duration::from_secs(15);
    static CACHE: std::sync::Mutex<Vec<Entry>> = std::sync::Mutex::new(Vec::new());
    /// The last definite verdict (`Open` or `Held`) per key, kept whatever the
    /// TTL entry later says.
    #[allow(clippy::type_complexity)]
    static LAST_DEFINITE: std::sync::Mutex<Vec<(Key, PrVerdict, Option<(String, String)>)>> =
        std::sync::Mutex::new(Vec::new());
    let Some(pr) = snapshot.integration_pr.as_mut() else {
        return;
    };
    // The release setting names where the card's pull request goes; a run based
    // on its integration branch would otherwise compare the branch with itself.
    if !release.target.is_empty() {
        pr.base = release.target.clone();
    }
    let key: Key = (repo.to_path_buf(), pr.base.clone(), pr.branch.clone());
    // The head the forge shows now; a cached answer holds only for that head.
    // The target branch's head counts too: when it moves, mergeability
    // changes without the pull request head moving.
    let head_now = |branch: &str| {
        let open = forge.find_open(branch).ok().flatten()?;
        let head = forge.status(open.number).ok().map(|st| st.head_sha)?;
        Some((head, target_head(repo, &pr.base)))
    };
    let cached = CACHE.lock().ok().and_then(|cache| {
        cache
            .iter()
            .find(|(k, at, _, _, fallback)| {
                *k == key && at.elapsed() < if *fallback { UNKNOWN_TTL } else { PR_LOOK_TTL }
            })
            .map(|(_, _, verdict, head, fallback)| (verdict.clone(), head.clone(), *fallback))
    });
    // The last definite answer, however old: what stands while the forge is down.
    let last_definite = LAST_DEFINITE.lock().ok().and_then(|last| {
        last.iter()
            .find(|(k, _, _)| *k == key)
            .map(|(_, verdict, head)| (verdict.clone(), head.clone()))
    });
    let cached = cached.and_then(|(verdict, head, fallback)| {
        if fallback || verdict == PrVerdict::Gone {
            return Some(verdict);
        }
        head.as_ref()?;
        match head_now(&pr.branch) {
            now if now == head => Some(verdict),
            // The forge could not say what the head is: not a new head.
            None => Some(verdict),
            Some(_) => None,
        }
    });
    let verdict = cached.unwrap_or_else(|| {
        let head = head_now(&pr.branch);
        let judged = judge_integration_pr(repo, &pr.base, &pr.branch, release, forge);
        // A stand-in is kept for a short while, so a forge that is down is not
        // asked again by every request.
        let unknown = judged == PrVerdict::Unknown;
        let fallback = unknown;
        let verdict = match judged {
            // A forge that cannot answer (a spent rate limit, a network blip,
            // the wrong account) must not turn a held pull request into a card:
            // the last definite verdict stands. With none, git already says the
            // branch has something to merge, so the card shows without a URL.
            PrVerdict::Unknown => match &last_definite {
                Some((definite, _)) => definite.clone(),
                None => PrVerdict::Open {
                    url: None,
                    head: None,
                },
            },
            verdict => verdict,
        };
        let head = if unknown {
            last_definite.and_then(|(_, h)| h)
        } else {
            head
        };
        if !unknown
            && matches!(verdict, PrVerdict::Open { .. } | PrVerdict::Held)
            && let Ok(mut last) = LAST_DEFINITE.lock()
        {
            last.retain(|(k, _, _)| *k != key);
            last.push((key.clone(), verdict.clone(), head.clone()));
        }
        if let Ok(mut cache) = CACHE.lock() {
            cache.retain(|(k, _, _, _, _)| *k != key);
            cache.push((
                key,
                std::time::Instant::now(),
                verdict.clone(),
                head,
                fallback,
            ));
        }
        verdict
    });
    match verdict {
        PrVerdict::Gone | PrVerdict::Held | PrVerdict::Unknown => snapshot.integration_pr = None,
        PrVerdict::Open { url, head } => {
            pr.url = url;
            // `Open` is clean and green by construction, at `head` when known.
            pr.summary.checks_passed = head.is_some();
            pr.head = head;
        }
    }
}

/// Who a Ready task's land step waits on, as the engine's tick reads it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct LandWaits {
    /// Tasks the engine lands by itself (`auto`, or `checks` once the forge
    /// agrees): a merge under way, never the person's.
    pub engine: std::collections::BTreeSet<String>,
    /// Tasks whose land step waits for the person's Accept: the policy asks, or
    /// the real diff touches a protected path the task did not declare, or its
    /// branch has commits after its review.
    pub person: std::collections::BTreeSet<String>,
    /// Tasks that must not land at their branch tip (it is past the commit the
    /// review saw, or unreadable), with the reason: the planner holds them and
    /// raises a card, so they are the person's, but an Accept would be refused.
    pub held: BTreeMap<String, String>,
    /// Tasks whose approval names their branch tip and may land there
    /// ([`shprd_core::tick::approval_matches`]): what the task card's
    /// `approved` flag says.
    pub approved: std::collections::BTreeSet<String>,
    /// Tasks whose Accept is already recorded for the commit their review saw: the
    /// person has nothing left to accept, so no board offers an Accept step again.
    pub accepted: std::collections::BTreeSet<String>,
    /// What an engine-landed task is waiting for, when it waits on its pull
    /// request's checks: the words its Merging row shows in place of "Landing".
    pub reasons: BTreeMap<String, String>,
    /// The accepted tasks waiting to land, in the order accepted: the first is
    /// landing now, the rest wait their turn.
    pub queue: Vec<String>,
    /// The queue's head and why it cannot go on yet (the free-disk floor), if
    /// the land step is waiting.
    pub hold: Option<(String, String)>,
}

/// The config a tick reads, for a board that must agree with the engine.
pub(crate) fn board_config(
    repo: &std::path::Path,
    home: Option<&std::path::Path>,
) -> shprd_core::config::Config {
    let global = home.map(|home| home.join(".config").join("shprd").join("config.toml"));
    let repo_file = repo.join(".shprd").join("config.toml");
    let base = shprd_core::config::load(global.as_deref(), Some(&repo_file))
        .unwrap_or_else(|_| shprd_core::config::from_layers(&[]));
    match home {
        Some(home) => crate::tick::pass_config(home, repo, &base).0,
        None => base,
    }
}

/// Reads a failed task the engine will send back by itself as Queued ("Going
/// back: waiting for a free slot"): nothing is left for a person to decide, so
/// it is not Needs you and raises nothing in For you.
pub(crate) fn apply_going_back(
    snapshot: &mut SnapshotDto,
    state: &RunState,
    config: &shprd_core::config::Config,
) {
    for task in &mut snapshot.tasks {
        if task.derived.status != DerivedStatusDto::NeedsYou {
            continue;
        }
        let Some(found) = state.tasks.get(&task.id) else {
            continue;
        };
        if shprd_core::tick::going_back(state, found, config.review.rounds, config.review.must_fix)
        {
            task.derived.status = DerivedStatusDto::Queued;
            task.derived.need = None;
            task.derived.reason = Some(shprd_views::derived::GOING_BACK.to_string());
            task.derived.for_you = false;
        }
    }
}

/// Gives a queued task the last pass held back for sharing files with a running
/// task the waited-on task and the files as its reason.
///
/// The hold is only ever the planner's: a Start from the row is not planned by
/// the tick, so it goes ahead and the task is no longer queued.
pub(crate) fn apply_overlaps(snapshot: &mut SnapshotDto, state: &RunState) {
    let Some(facts) = last_facts(state) else {
        return;
    };
    for task in &mut snapshot.tasks {
        let Some(overlap) = facts.overlaps.get(&task.id) else {
            continue;
        };
        if !matches!(
            task.derived.status,
            DerivedStatusDto::ToDo | DerivedStatusDto::Queued
        ) {
            continue;
        }
        // The status stays To do so the row still offers Start: a start from the row
        // goes ahead of the hold.
        task.derived.need = None;
        task.derived.reason = Some(shprd_core::overlap::wait_reason(
            &overlap.on,
            &overlap.files,
        ));
        task.derived.for_you = false;
    }
}

/// Sorts the tasks at the land gate into the engine's and the person's.
///
/// It reads what a tick reads (the settings, then the repository's config; a
/// repository with no remote lands on its integration branch, any other on its
/// base, the protected list outranking the merge policy), so the board and the
/// engine agree about whose turn it is. Only tasks that pass `ready_to_land` are
/// asked about, so git runs for the few at the gate.
pub(crate) fn land_waits(
    repo: &std::path::Path,
    home: Option<&std::path::Path>,
    state: &RunState,
) -> LandWaits {
    if state.run.is_none() {
        return Default::default();
    }
    let config = board_config(repo, home);
    // The facts the last tick pass planned from: the same `local`, protected
    // list and branch tips, so the board cannot disagree with the land step.
    let facts = last_facts(state).unwrap_or_else(|| {
        // No pass has run yet in this process (a restart): read the same inputs
        // once from the repository, as a pass would (the worker decides `local`
        // with this same function). Nothing is remembered from before the
        // restart, and no tip is assumed.
        let local = shprd_git::land::lands_locally(&shprd_git::git::Git::new(repo));
        let protected = state
            .tasks
            .values()
            .filter(|task| shprd_core::rules::ready_to_land(task).is_ok())
            .filter(|task| {
                !shprd_git::changed::protected_hold_for_task(repo, home, state, task).is_empty()
            })
            .map(|task| task.id.clone())
            .collect();
        let tips = crate::tick::read_tips(repo, state);
        shprd_core::tick::Facts {
            local,
            protected,
            tips: tips.tips,
            moved: tips.moved,
            ..Default::default()
        }
    });
    let mut waits = LandWaits {
        queue: shprd_core::tick::landing_queue(state, &facts),
        hold: land_hold(state),
        ..LandWaits::default()
    };
    for task in state.tasks.values().filter(|task| {
        !matches!(
            task.status,
            shprd_core::state::TaskStatus::Integrated | shprd_core::state::TaskStatus::Dropped
        ) && shprd_core::rules::ready_to_land(task).is_ok()
    }) {
        if shprd_core::tick::approval_matches(task, facts.tip(&task.id)) {
            waits.approved.insert(task.id.clone());
        }
        if state.accepted_at.contains_key(&task.id)
            && shprd_core::rules::reviewed_head(task)
                .is_some_and(|head| shprd_core::rules::approved_at(task, head))
        {
            waits.accepted.insert(task.id.clone());
        }
        // A task whose tip is past its review never lands by itself: the planner
        // holds it and raises its card, so it is the person's, never Landing,
        // and the reason is what its Accept would be refused with.
        if facts.held_at_tip(task) {
            let reason = facts
                .tip(&task.id)
                .and_then(|tip| shprd_core::rules::may_land(task, tip).err())
                .map(|err| err.to_string())
                .unwrap_or_else(|| {
                    format!(
                        "{}'s branch tip cannot be read, so it does not land until it reads and matches the reviewed commit",
                        task.id
                    )
                });
            waits.held.insert(task.id.clone(), reason);
        } else if shprd_core::tick::awaits_person_from(&config, state, &facts, task) {
            waits.person.insert(task.id.clone());
        } else {
            waits.engine.insert(task.id.clone());
            if let Some(reason) = shprd_core::tick::land_wait_reason(&config, state, &facts, task) {
                waits.reasons.insert(task.id.clone(), reason);
            }
        }
    }
    waits
}

/// Reads each Ready task as the engine's land step does.
///
/// A Ready task the engine lands by itself is Landing (a merge under way), never
/// the person's. One that waits for the person's Accept is For you and carries
/// `awaits_accept`, so every board offers its Accept button. A task that is not
/// Ready (still working, or needing something) is left as it reads.
pub(crate) fn apply_landing(snapshot: &mut SnapshotDto, waits: &LandWaits) {
    for task in &mut snapshot.tasks {
        // The card's `approved` is the land step's own reading of the approval,
        // at the tip the land sort just read.
        if let Some(pr) = task.pr.as_mut()
            && (waits.person.contains(&task.id)
                || waits.engine.contains(&task.id)
                || waits.held.contains_key(&task.id))
        {
            pr.approved = waits.approved.contains(&task.id);
        }
        // A held task's "branch moved" card reads the row Needs you (shprd found
        // it), which is not the person's by the status alone: the person must
        // send it back or drop it, so the row is theirs and has a place in the
        // needs list.
        if task.derived.status == DerivedStatusDto::NeedsYou
            && let Some(reason) = waits.held.get(&task.id)
        {
            task.derived.for_you = true;
            task.awaits_accept = false;
            task.accept_blocked = Some(reason.clone());
            continue;
        }
        if task.derived.status != DerivedStatusDto::Ready {
            continue;
        }
        if let Some(reason) = waits.held.get(&task.id) {
            // The person's to act on (send it back or drop it), with no Accept
            // to press: the reason says why, on the row as well as the card.
            task.derived.for_you = true;
            task.awaits_accept = false;
            task.accept_blocked = Some(reason.clone());
            task.derived.reason = Some(reason.clone());
            continue;
        }
        // A Ready row whose Accept the rules refuse (a landing check that
        // failed, a review that does not count) has no Accept to press either.
        if let Some(reason) = task.accept_blocked.clone() {
            task.derived.for_you = true;
            task.awaits_accept = false;
            task.derived.reason = Some(reason);
            continue;
        }
        // A recorded Accept is a person's answer given: whatever else the land step
        // is doing, the person is never asked to accept it again.
        if waits.accepted.contains(&task.id)
            && !waits.engine.contains(&task.id)
            && !waits.held.contains_key(&task.id)
        {
            task.derived.status = DerivedStatusDto::Merging;
            task.derived.need = None;
            task.derived.reason = Some(ACCEPTED_WAITING.to_string());
            task.derived.for_you = false;
            task.awaits_accept = false;
            continue;
        }
        if waits.engine.contains(&task.id) {
            task.derived.status = DerivedStatusDto::Merging;
            task.derived.need = None;
            let place = waits.queue.iter().position(|id| *id == task.id);
            if let Some(place) = place {
                task.landing_place = Some(place as u32 + 1);
                task.landing_total = Some(waits.queue.len() as u32);
            }
            task.derived.reason = Some(
                waits
                    .reasons
                    .get(&task.id)
                    .cloned()
                    .or_else(|| {
                        waits
                            .hold
                            .as_ref()
                            .filter(|(held, _)| *held == task.id)
                            .map(|(_, reason)| reason.clone())
                    })
                    .or_else(|| {
                        place.map(|place| {
                            format!(
                                "{} {} of {}",
                                shprd_views::derived::LANDING,
                                place + 1,
                                waits.queue.len()
                            )
                        })
                    })
                    .unwrap_or_else(|| shprd_views::derived::LANDING.to_string()),
            );
            task.derived.for_you = false;
        } else if waits.person.contains(&task.id) {
            task.derived.for_you = true;
            task.awaits_accept = true;
        }
    }
}

/// Builds the one needs list and its count, from the board as the passes above
/// left it. Run after them, with [`apply_row_action`].
///
/// A task counts when it reads Needs you and is the person's; a Ready task is
/// listed. The pull request is the person's. A run-wide card is the person's
/// unless it is a notice or the coordinator settles it; cards with one key are
/// one row, and a card an open ask quotes is that ask's, so it has no row.
pub(crate) fn apply_needs_you(snapshot: &mut SnapshotDto) {
    use crate::dto::{CardKindDto, NeedsYouDto, NeedsYouItemDto, NeedsYouKindDto};
    let live = |task: &&TaskDto| task.status != crate::dto::TaskStatusDto::Dropped;
    let mut items = Vec::new();
    if let Some(pr) = &snapshot.integration_pr {
        items.push(NeedsYouItemDto {
            kind: NeedsYouKindDto::IntegrationPr,
            task: None,
            key: String::new(),
            text: format!("Review the pull request into {}", pr.base),
        });
    }
    for task in snapshot.tasks.iter().filter(live) {
        let kind = match task.derived.status {
            DerivedStatusDto::NeedsYou if task.derived.for_you => NeedsYouKindDto::Task,
            // A held Ready task is the person's to act on, so it is counted.
            DerivedStatusDto::Ready if task.derived.for_you && task.accept_blocked.is_some() => {
                NeedsYouKindDto::Task
            }
            DerivedStatusDto::Ready => NeedsYouKindDto::Ready,
            _ => continue,
        };
        items.push(NeedsYouItemDto {
            kind,
            task: Some(task.id.clone()),
            key: String::new(),
            text: task
                .derived
                .reason
                .clone()
                .unwrap_or_else(|| task.title.clone()),
        });
    }
    // A task's card follows its task's row: it is for the person exactly when
    // the list has a row for that task, so an agent's operational card is not.
    let rows: std::collections::HashSet<String> =
        items.iter().filter_map(|item| item.task.clone()).collect();
    for need in &mut snapshot.needs {
        if let Some(task) = &need.task {
            need.for_you = rows.contains(task);
        }
    }
    let open: std::collections::HashSet<&str> =
        snapshot.asks.iter().map(|ask| ask.id.as_str()).collect();
    let mut keys = std::collections::HashSet::new();
    for need in &snapshot.needs {
        if need.task.is_some() || !need.for_you || need.kind == CardKindDto::Notice {
            continue;
        }
        if quoted(&need.body)
            .iter()
            .any(|part| open.contains(part.as_str()))
        {
            continue;
        }
        let key = if need.key.is_empty() {
            format!("need:{}", need.seq)
        } else {
            need.key.clone()
        };
        if !keys.insert(key.clone()) {
            continue;
        }
        items.push(NeedsYouItemDto {
            kind: NeedsYouKindDto::RunWide,
            task: None,
            key,
            text: need.body.lines().next().unwrap_or_default().to_string(),
        });
    }
    let count = items
        .iter()
        .filter(|item| item.kind != NeedsYouKindDto::Ready)
        .count() as u32;
    snapshot.needs_you = Some(NeedsYouDto { count, items });
}

/// Every backticked word in a piece of text, trimmed.
fn quoted(text: &str) -> Vec<String> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .map(|part| part.trim().to_string())
        .collect()
}

/// Sets each task's `row_action` from its derived status, `for_you` and
/// `awaits_accept`: the one place the review button's word is decided. Run last,
/// after every pass that changes those.
pub(crate) fn apply_row_action(snapshot: &mut SnapshotDto) {
    for task in &mut snapshot.tasks {
        task.row_action = row_action_of(task);
    }
}

/// The review button's word for one task. No task waits for an Accept any more
/// (the run's pull request is the person's one gate), so the word is Review,
/// or the verb that works where the rules refuse a landing.
pub(crate) fn row_action_of(task: &TaskDto) -> RowActionDto {
    // A Ready row whose landing is refused names the button that works.
    if task.derived.status == DerivedStatusDto::Ready
        && task
            .accept_blocked
            .as_deref()
            .is_some_and(|b| !b.is_empty())
    {
        return if task.override_releases {
            RowActionDto::Override
        } else {
            RowActionDto::Reopen
        };
    }
    RowActionDto::Review
}

/// What a Ready task says once its Accept is recorded and the land step has not
/// taken it up yet.
pub const ACCEPTED_WAITING: &str = "Accepted: waiting to land";

/// Reads each task with an open coordinator proposal (`propose-<verb>-<n>`) as
/// the person's, whatever state it is in: a queued task, one waiting on another,
/// a stuck one. The proposal is a decision only the person can make, so the
/// row reads Needs you · asks and is For you, and its boards draw the card's
/// Confirm and Decline buttons on it. A landed or dropped task is history.
///
/// Run after the passes that rewrite the words (landing, the start queue,
/// going back), which would otherwise hide it, and before [`apply_row_action`].
pub(crate) fn apply_proposals(snapshot: &mut SnapshotDto) {
    let proposals: std::collections::BTreeMap<&str, &AskDto> = snapshot
        .asks
        .iter()
        .filter(|ask| ask.id.starts_with("propose-"))
        .map(|ask| (ask.task.as_str(), ask))
        .collect();
    for task in &mut snapshot.tasks {
        let Some(ask) = proposals.get(task.id.as_str()) else {
            continue;
        };
        if matches!(
            task.status,
            crate::dto::TaskStatusDto::Integrated | crate::dto::TaskStatusDto::Dropped
        ) {
            continue;
        }
        task.derived.status = DerivedStatusDto::NeedsYou;
        task.derived.need = Some(crate::dto::NeedKindDto::Asks);
        task.derived.reason = ask
            .text
            .lines()
            .next()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .or(task.derived.reason.take());
        task.derived.for_you = true;
        task.awaits_accept = false;
    }
}

/// Words for a failed task whose retry already waits for a worker slot.
pub const RETRY_QUEUED: &str = "Retry waits for a worker slot";

/// Reads a failed task whose retry the coordinator already queued (`shprd agent
/// spawn` at the cap) as Queued: nothing is left for anyone to decide.
///
/// `waiting` are the task ids in the start queue. Only a task that reads Needs
/// you is touched, so a queued first start keeps its own words.
pub(crate) fn apply_start_queue(snapshot: &mut SnapshotDto, waiting: &[String]) {
    for task in &mut snapshot.tasks {
        if task.derived.status == DerivedStatusDto::NeedsYou && waiting.contains(&task.id) {
            task.derived.status = DerivedStatusDto::Queued;
            task.derived.need = None;
            task.derived.reason = Some(RETRY_QUEUED.to_string());
            task.derived.for_you = false;
        }
    }
}

/// Whether the card `body` names is about the attempt the task is on.
///
/// A card for a review that spent its rounds names its attempt, and it is
/// history once a newer attempt exists: the failure it named has been answered,
/// by a person's "retry" or by a spawn someone ran by hand.
fn card_is_current(task: &shprd_core::state::Task, body: &str) -> bool {
    match shprd_core::gate::card_attempt(&task.id, body) {
        Some(attempt) => task
            .latest_attempt()
            .is_none_or(|latest| latest.n <= attempt),
        None => true,
    }
}

/// Every ask still open at `now_ms`, oldest first.
///
/// A hook that timed out leaves its ask behind; it is no longer open, so it must
/// not appear here, or the two endpoints would disagree and a card would offer an
/// ask that answers with `Expired`.
pub(crate) fn open_asks(state: &RunState, now_ms: u64) -> Vec<AskDto> {
    let mut asks: Vec<&shprd_core::state::AskRecord> = state
        .asks
        .values()
        .filter(|ask| ask.is_open_at(now_ms))
        // A worker's question waits on the coordinator first: no card until the
        // coordinator passes it on.
        .filter(|ask| !state.awaits_coordinator(&ask.task, &ask.id))
        // A finished task has nothing left to decide, except a proposal to
        // close the run: that card is the run's, and hangs on a landed task
        // exactly when the run's work is done.
        .filter(|ask| {
            shprd_core::ask::is_close_proposal(&ask.id)
                || state.tasks.get(&ask.task).is_none_or(|task| {
                    !matches!(
                        task.status,
                        shprd_core::state::TaskStatus::Integrated
                            | shprd_core::state::TaskStatus::Dropped
                    )
                })
        })
        // A new attempt retires what the old one left open.
        .filter(|ask| {
            state
                .tasks
                .get(&ask.task)
                .is_none_or(|task| !ask.is_retired_by_newer_attempt(task))
        })
        // A card about a failed review is answered by a newer attempt, exactly
        // as its escalation is: one decision, one card on either list.
        .filter(|ask| {
            state
                .tasks
                .get(&ask.task)
                .is_none_or(|task| card_is_current(task, &ask.text))
        })
        // A scope card an older build raised is moot: declared paths are a
        // hint now, so no client draws one.
        .filter(|ask| !shprd_core::ask::is_scope_card(&ask.id))
        .collect();
    asks.sort_by(|left, right| {
        left.created_at_ms
            .cmp(&right.created_at_ms)
            .then_with(|| left.task.cmp(&right.task))
    });
    asks.into_iter().map(ask).collect()
}

/// One ask as a card draws it.
pub(crate) fn ask(record: &shprd_core::state::AskRecord) -> AskDto {
    AskDto {
        id: record.id.clone(),
        task: record.task.clone(),
        kind: record.kind.into(),
        text: record.text.clone(),
        options: record.options.clone(),
        created_at_ms: record.created_at_ms,
        expires_at_ms: record.expires_at_ms,
    }
}

/// One task, with its attempts in the order they were made, and the word a
/// person sees for it at `now_ms`.
///
/// The derived word comes from the same projector `shprd status` prints
/// ([`shprd_views::status::reading`]), so a card and the CLI agree while an ask
/// is open. A task the fold has no signal for — impossible for one in the plan
/// — reads as nothing started rather than failing the whole snapshot.
pub(crate) fn task_of(state: &RunState, task: &shprd_core::state::Task, now_ms: u64) -> TaskDto {
    task_of_indexed(
        state,
        &shprd_views::cards::EscalationIndex::new(state),
        task,
        now_ms,
    )
}

/// [`task_of`] with the escalations indexed once per fold.
fn task_of_indexed(
    state: &RunState,
    index: &shprd_views::cards::EscalationIndex<'_>,
    task: &shprd_core::state::Task,
    now_ms: u64,
) -> TaskDto {
    let derived = status::reading_indexed(state, index, &task.id, now_ms).unwrap_or_default();
    // A stalled review is the coordinator's to settle: no row offers the person
    // an "Accept anyway".
    let accept_anyway = false;
    let _ = now_ms;
    TaskDto {
        id: task.id.clone(),
        title: task.title.clone(),
        status: task.status.into(),
        mode: task.mode.into(),
        findings: task.findings.clone(),
        derived: TaskDerivedDto {
            status: DerivedStatusDto::from(derived.status),
            need: derived.needs.map(NeedKindDto::from),
            for_you: derived.is_for_you(),
            reason: derived.reason,
        },
        scope: task.scope.clone(),
        acceptance: task.acceptance.clone(),
        tags: task.tags.clone(),
        skills: task.skills.clone(),
        deps: task.deps.clone(),
        dropped_reason: task.dropped_reason.clone(),
        last_status: task.last_status.as_ref().map(|status| TaskProgressDto {
            message: status.message.clone(),
            progress: status.progress,
            seq: status.seq,
        }),
        coordinator_ask: coordinator_ask(state, &task.id),
        attempts: task.attempts.iter().map(attempt).collect(),
        pr: task.pr.as_ref().map(|pr| task_pr(state, task, pr)),
        space: None,
        phase: task
            .tags
            .iter()
            .find_map(|tag| tag.strip_prefix("phase:"))
            .map(|word| word.trim().to_string())
            .filter(|word| !word.is_empty()),
        accepted_failure: shprd_core::rules::accepted_after_failure(task),
        accept_blocked: accept_blocked(task),
        override_releases: override_releases(task),
        accept_anyway,
        spent_findings: if accept_anyway {
            shprd_core::gate::spent_findings(task)
        } else {
            Vec::new()
        },
        awaits_accept: false,
        landing_place: None,
        landing_total: None,
        row_action: RowActionDto::Review,
        added_at_ms: task.added_at_ms,
        touched_at_ms: task.touched_at_ms,
    }
}

/// The newest question of `task` that sits with the coordinator: still waiting
/// on it, or answered by it. A question passed on to the person is a card, not
/// this.
fn coordinator_ask(state: &RunState, task: &str) -> Option<shprd_api::dto::CoordinatorAskDto> {
    state
        .asks
        .values()
        .filter(|ask| ask.task == task)
        .filter(|ask| {
            state.awaits_coordinator(&ask.task, &ask.id)
                || state.answered_by_coordinator(&ask.task, &ask.id)
        })
        .max_by_key(|ask| ask.raised_seq)
        .map(|ask| shprd_api::dto::CoordinatorAskDto {
            id: ask.id.clone(),
            question: ask.text.clone(),
            answer: ask.answer.as_ref().map(|answer| answer.text.clone()),
        })
}

/// Why landing would refuse a live task now, in the rule's own words.
fn accept_blocked(task: &shprd_core::state::Task) -> Option<String> {
    use shprd_core::state::TaskStatus;
    if matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped) {
        return None;
    }
    shprd_core::rules::ready_to_land(task)
        .err()
        .map(|err| err.to_string())
}

/// Whether a person's override would release `task`: landing refuses it only
/// because its review shares the worker's vendor. Read from the rule's own
/// error, never from its sentence.
fn override_releases(task: &shprd_core::state::Task) -> bool {
    use shprd_core::state::TaskStatus;
    if matches!(task.status, TaskStatus::Integrated | TaskStatus::Dropped) {
        return false;
    }
    matches!(
        shprd_core::rules::ready_to_land(task),
        Err(shprd_core::rules::RuleError::ReviewNotIndependent { .. })
    )
}

/// The facts the last tick pass planned from, by repository and run.
///
/// It is empty after a restart until the first pass; nothing that decides a
/// landing reads it (Accept and the land step read the tip themselves), and
/// the board falls back to reading the repository.
static LAST_FACTS: std::sync::Mutex<BTreeMap<(String, String), shprd_core::tick::Facts>> =
    std::sync::Mutex::new(BTreeMap::new());

/// The key a run's facts are kept under: its repository and its id, so two
/// repositories with a run of the same name do not read each other's.
fn facts_key(run: &shprd_core::state::RunInfo) -> (String, String) {
    (run.repo.clone(), run.run_id.clone())
}

/// Remembers the facts a tick pass of `state`'s run planned from, so the board
/// decides approval and who lands from the same inputs the planner used.
pub(crate) fn remember_facts(state: &RunState, facts: &shprd_core::tick::Facts) {
    let Some(run) = state.run.as_ref() else {
        return;
    };
    if let Ok(mut all) = LAST_FACTS.lock() {
        all.insert(facts_key(run), facts.clone());
    }
}

/// The landing queue's head and why it is waiting, per run: set by the land
/// step when it cannot go on (the free-disk floor), cleared when it can.
static LAND_HOLD: std::sync::Mutex<BTreeMap<(String, String), (String, String)>> =
    std::sync::Mutex::new(BTreeMap::new());

/// Remembers that `task`, the head of the landing queue, waits for `reason`.
pub(crate) fn remember_land_hold(run: &shprd_core::state::RunInfo, task: &str, reason: &str) {
    if let Ok(mut all) = LAND_HOLD.lock() {
        all.insert(facts_key(run), (task.to_string(), reason.to_string()));
    }
}

/// Forgets the wait: the land step went on, or has nothing to land.
pub(crate) fn forget_land_hold(run: &shprd_core::state::RunInfo) {
    if let Ok(mut all) = LAND_HOLD.lock() {
        all.remove(&facts_key(run));
    }
}

/// The task the land step is waiting on, and why, if it is.
fn land_hold(state: &RunState) -> Option<(String, String)> {
    let run = state.run.as_ref()?;
    LAND_HOLD.lock().ok()?.get(&facts_key(run)).cloned()
}

/// The facts the last tick pass of `state`'s run planned from, if there was one.
fn last_facts(state: &RunState) -> Option<shprd_core::tick::Facts> {
    let run = state.run.as_ref()?;
    LAST_FACTS.lock().ok()?.get(&facts_key(run)).cloned()
}

/// One task's pull request, as its card draws it.
fn task_pr(
    state: &RunState,
    task: &shprd_core::state::Task,
    pr: &shprd_core::state::PrInfo,
) -> TaskPrDto {
    let tip = last_facts(state).and_then(|facts| facts.tip(&task.id).map(str::to_string));
    TaskPrDto {
        number: pr.number,
        url: pr.url.clone(),
        head: pr.head.clone(),
        state: if pr.merged {
            PrStateDto::Merged
        } else {
            PrStateDto::Open
        },
        // Approved only at the tip a landing pushes, and only where that tip
        // may land, as the planner decides it. Before a pass has read the tip
        // this reads not approved; the board's land sort reads the tip itself
        // and sets it again ([`apply_landing`]).
        // A merged pull request keeps the approval it landed with.
        approved: if pr.merged {
            pr.approved_head.is_some()
        } else {
            shprd_core::tick::approval_matches(task, tip.as_deref())
        },
    }
}

/// One attempt, with its report, gates and reviews.
fn attempt(attempt: &shprd_core::state::Attempt) -> AttemptDto {
    AttemptDto {
        n: attempt.n,
        agent: attempt.agent.clone(),
        model: attempt.model.clone(),
        worktree: attempt.worktree.clone(),
        branch: attempt.branch.clone(),
        report: attempt.report.as_ref().map(report),
        gates: attempt
            .gates
            .iter()
            .map(|gate| GateDto {
                gate: gate.gate.clone(),
                passed: gate.passed,
                findings: gate
                    .findings
                    .iter()
                    .map(|finding| FindingDto {
                        severity: finding.severity.into(),
                        title: finding.title.clone(),
                        location: finding.location.clone(),
                        detail: finding.detail.clone(),
                    })
                    .collect(),
                proven: gate.source.is_some(),
            })
            .collect(),
        reviews: attempt
            .reviews
            .iter()
            .map(|review| ReviewDto {
                reviewer: review.reviewer.clone(),
                degraded: review.degraded,
                screenshots_unseen: review
                    .note
                    .as_deref()
                    .is_some_and(|note| note.contains(shprd_core::review::SCREENSHOTS_UNSEEN_NOTE)),
            })
            .collect(),
    }
}

/// What an agent reported about an attempt.
fn report(report: &shprd_core::state::Report) -> ReportDto {
    ReportDto {
        status: report.status.into(),
        summary: report.summary.clone(),
        tests: report.tests.clone(),
        checks: report
            .checks
            .iter()
            .map(|check| crate::dto::CheckDto {
                gate: check.gate.clone(),
                command: check.command.clone(),
                exit_code: check.exit_code,
                output_tail: check.output_tail.clone(),
            })
            .collect(),
        changed_paths: report.changed_paths.clone(),
        commit: report.commit.clone(),
        skills_used: report.skills_used.clone(),
        proofs: report.proofs.clone(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{LandWaits, PrVerdict, RunState, judge_integration_pr, snapshot};
    use crate::dto::{DerivedStatusDto, NeedKindDto, TaskStatusDto};
    use shprd_core::ask::AskKind;
    use shprd_core::event::{Actor, Event, EventKind};
    use shprd_core::state::{AskAnswerRecord, AskRecord};

    #[test]
    fn a_report_carries_the_proof_it_named() {
        let report = shprd_core::state::Report {
            status: shprd_core::event::ReportStatus::Completed,
            summary: "s".to_string(),
            tests: Vec::new(),
            checks: Vec::new(),
            changed_paths: Vec::new(),
            commit: None,
            skills_used: Vec::new(),
            proofs: vec![".shprd/proof/T5-usage.txt".to_string()],
        };
        assert_eq!(
            super::report(&report).proofs,
            vec![".shprd/proof/T5-usage.txt".to_string()]
        );
    }

    #[test]
    fn a_review_says_when_no_reviewer_saw_the_screenshots() {
        let review = |note: Option<&str>| shprd_core::state::ReviewRequest {
            reviewer: String::from("pi"),
            degraded: false,
            note: note.map(str::to_string),
            head: None,
            seq: 1,
            at_ms: 0,
        };
        let attempt = shprd_core::state::Attempt {
            n: 1,
            agent: String::from("claude"),
            model: None,
            worktree: String::from("/wt/T1"),
            branch: String::from("shprd/r1/T1"),
            spawn_seq: Some(1),
            stopped: false,
            reopened: false,
            clash_fix: None,
            report: None,
            gates: Vec::new(),
            reviews: vec![
                review(Some(shprd_core::review::SCREENSHOTS_UNSEEN_NOTE)),
                review(Some("out of quota; moved on")),
                review(None),
            ],
        };
        let seen: Vec<bool> = super::attempt(&attempt)
            .reviews
            .iter()
            .map(|r| r.screenshots_unseen)
            .collect();
        assert_eq!(seen, vec![true, false, false]);
    }

    /// The moment the tests read the snapshot at.
    const NOW: u64 = 1_700_000_000_000;

    fn record(id: &str, expires_at_ms: Option<u64>, answer: Option<&str>) -> AskRecord {
        AskRecord {
            id: id.to_string(),
            task: "T1".to_string(),
            kind: AskKind::Permission,
            text: "Run: cargo test".to_string(),
            options: Vec::new(),
            created_at_ms: 1_000,
            expires_at_ms,
            raised_seq: 1,
            answer: answer.map(|text| AskAnswerRecord {
                text: text.to_string(),
                seq: 2,
            }),
        }
    }

    /// A run with one queued task `T1`.
    fn run_with_a_task() -> RunState {
        RunState::fold(&task_events()).expect("the fixture log folds")
    }

    /// [`run_with_a_task`] after attempt 1 handed in commit `abc1234`.
    fn run_with_a_reported_commit() -> RunState {
        let mut events = task_events();
        for (seq, kind) in [
            (
                3,
                EventKind::Spawned {
                    task: "T1".to_string(),
                    attempt: 1,
                    agent: "claude".to_string(),
                    model: None,
                    worktree: "/wt".to_string(),
                    branch: "b".to_string(),
                },
            ),
            (
                4,
                EventKind::Reported {
                    task: "T1".to_string(),
                    attempt: 1,
                    status: shprd_core::event::ReportStatus::Completed,
                    summary: "done".to_string(),
                    tests: Vec::new(),
                    checks: Vec::new(),
                    changed_paths: Vec::new(),
                    commit: Some("abc1234".to_string()),
                    skills_used: Vec::new(),
                    proofs: Vec::new(),
                },
            ),
        ] {
            events.push(Event {
                seq,
                at_ms: NOW,
                actor: Actor::Engine,
                kind,
            });
        }
        RunState::fold(&events).expect("the fixture log folds")
    }

    /// The events behind [`run_with_a_task`].
    fn task_events() -> Vec<Event> {
        vec![
            Event {
                seq: 1,
                at_ms: NOW,
                actor: Actor::Engine,
                kind: EventKind::RunStarted {
                    run_id: "r1".to_string(),
                    repo: "/repo/shprd".to_string(),
                    base_branch: "main".to_string(),
                    integration_branch: "integration/m9".to_string(),
                },
            },
            Event {
                seq: 2,
                at_ms: NOW,
                actor: Actor::Engine,
                kind: EventKind::TaskAdded {
                    task: "T1".to_string(),
                    title: "a task".to_string(),
                    scope: vec!["a.txt".to_string()],
                    acceptance: vec!["it works".to_string()],
                    tags: Vec::new(),
                    skills: Vec::new(),
                    deps: Vec::new(),
                },
            },
        ]
    }

    #[test]
    fn accepted_failure_is_true_exactly_when_the_rule_says_so() {
        let mut events = task_events();
        for (seq, kind) in [
            (
                3,
                EventKind::Spawned {
                    task: "T1".to_string(),
                    attempt: 1,
                    agent: "claude".to_string(),
                    model: None,
                    worktree: "/wt".to_string(),
                    branch: "b".to_string(),
                },
            ),
            (
                4,
                EventKind::Reported {
                    task: "T1".to_string(),
                    attempt: 1,
                    status: shprd_core::event::ReportStatus::Completed,
                    summary: "done".to_string(),
                    tests: Vec::new(),
                    checks: Vec::new(),
                    changed_paths: Vec::new(),
                    commit: None,
                    skills_used: Vec::new(),
                    proofs: Vec::new(),
                },
            ),
        ] {
            events.push(Event {
                seq,
                at_ms: NOW,
                actor: Actor::Engine,
                kind,
            });
        }
        events.push(Event {
            seq: 5,
            at_ms: NOW,
            actor: Actor::Engine,
            kind: EventKind::GateFailed {
                task: "T1".to_string(),
                attempt: 1,
                gate: "review".to_string(),
                findings: Vec::new(),
                source: None,
            },
        });
        let run = RunState::fold(&events).expect("folds");
        let before = snapshot(&run, NOW);
        assert!(!before.tasks[0].accepted_failure);
        events.push(Event {
            seq: 6,
            at_ms: NOW,
            actor: Actor::Human,
            kind: EventKind::Override {
                task: "T1".to_string(),
                rule: shprd_core::rules::INTEGRATE_AFTER_FAILED_GATE.to_string(),
                reason: "take it as it is".to_string(),
                attempt: None,
                gate: None,
            },
        });
        let run = RunState::fold(&events).expect("folds");
        let after = snapshot(&run, NOW);
        assert!(after.tasks[0].accepted_failure);
        let task = run.tasks.get("T1").expect("T1");
        assert!(shprd_core::rules::accepted_after_failure(task));
    }

    /// `T1` handed in and review-passed by a reviewer that is `degraded` or
    /// not; `checks` is whether its hand-in carries a passing check.
    fn passed_events(degraded: bool, checks: bool) -> Vec<Event> {
        let mut events = task_events();
        let ev = |seq, kind| Event {
            seq,
            at_ms: NOW,
            actor: Actor::Engine,
            kind,
        };
        events.push(ev(
            3,
            EventKind::Spawned {
                task: "T1".to_string(),
                attempt: 1,
                agent: "claude".to_string(),
                model: None,
                worktree: "/wt".to_string(),
                branch: "b".to_string(),
            },
        ));
        events.push(ev(
            4,
            EventKind::Reported {
                task: "T1".to_string(),
                attempt: 1,
                status: shprd_core::event::ReportStatus::Completed,
                summary: "done".to_string(),
                tests: Vec::new(),
                checks: if checks {
                    vec![shprd_core::event::CheckReport::passed(
                        "lint",
                        "npm run lint",
                    )]
                } else {
                    Vec::new()
                },
                changed_paths: Vec::new(),
                commit: None,
                skills_used: Vec::new(),
                proofs: Vec::new(),
            },
        ));
        events.push(ev(
            5,
            EventKind::ReviewRequested {
                task: "T1".to_string(),
                attempt: 1,
                reviewer: "claude/m1".to_string(),
                degraded,
                note: None,
                head: None,
            },
        ));
        events.push(ev(
            6,
            EventKind::GatePassed {
                task: "T1".to_string(),
                attempt: 1,
                gate: "review".to_string(),
                findings: Vec::new(),
                source: Some(shprd_core::event::ReviewSource {
                    reviewer: "claude/m1".to_string(),
                    findings_sha256: "ba7816bf8f01cfea".to_string(),
                    request_seq: 5,
                }),
            },
        ));
        events
    }

    /// QD3: a passed task held only by a same-vendor review says an override
    /// releases it; a task held for another reason does not.
    #[test]
    fn override_releases_is_set_for_a_same_vendor_hold_only() {
        let run = RunState::fold(&passed_events(true, true)).expect("folds");
        let board = snapshot(&run, NOW);
        assert!(board.tasks[0].accept_blocked.is_some());
        assert!(board.tasks[0].override_releases);

        let run = RunState::fold(&passed_events(true, false)).expect("folds");
        let board = snapshot(&run, NOW);
        assert!(board.tasks[0].accept_blocked.is_some());
        assert!(
            !board.tasks[0].override_releases,
            "no hand-in check is another hold"
        );

        let run = RunState::fold(&passed_events(false, true)).expect("folds");
        let board = snapshot(&run, NOW);
        assert!(board.tasks[0].accept_blocked.is_none());
        assert!(!board.tasks[0].override_releases);
    }

    #[test]
    fn accept_is_blocked_with_the_reason_when_landing_would_refuse() {
        // The T1 shape of jmanager run r1795398983: a hand-in no reviewer has
        // looked at is not ready to land, so Accept is offered disabled with
        // the rule's reason instead of recording an approval landing refuses.
        let mut events = task_events();
        for (seq, kind) in [
            (
                3,
                EventKind::Spawned {
                    task: "T1".to_string(),
                    attempt: 1,
                    agent: "claude".to_string(),
                    model: None,
                    worktree: "/wt".to_string(),
                    branch: "b".to_string(),
                },
            ),
            (
                4,
                EventKind::Reported {
                    task: "T1".to_string(),
                    attempt: 1,
                    status: shprd_core::event::ReportStatus::Completed,
                    summary: "done".to_string(),
                    tests: Vec::new(),
                    checks: vec![shprd_core::event::CheckReport::passed(
                        "lint",
                        "npm run lint",
                    )],
                    changed_paths: Vec::new(),
                    commit: None,
                    skills_used: Vec::new(),
                    proofs: Vec::new(),
                },
            ),
        ] {
            events.push(Event {
                seq,
                at_ms: NOW,
                actor: Actor::Engine,
                kind,
            });
        }
        let run = RunState::fold(&events).expect("folds");
        let task = run.tasks.get("T1").expect("T1");
        let expected = shprd_core::rules::ready_to_land(task)
            .expect_err("no review was requested")
            .to_string();
        let board = snapshot(&run, NOW);
        assert_eq!(
            board.tasks[0].accept_blocked.as_deref(),
            Some(expected.as_str())
        );
    }

    #[test]
    fn an_ask_of_a_finished_task_is_never_open_or_needs_you() {
        // An ask the log still holds open (raised after the landing, say) must
        // not reach the needs-you strip, For you or the badge once its task is
        // Integrated or Dropped.
        for status in [
            shprd_core::state::TaskStatus::Integrated,
            shprd_core::state::TaskStatus::Dropped,
        ] {
            let mut state = run_with_a_task();
            let record = record("q-1", None, None);
            std::sync::Arc::make_mut(&mut state.asks)
                .insert(("T1".to_string(), record.id.clone()), record);
            assert_eq!(snapshot(&state, NOW).asks.len(), 1, "open while queued");
            state.task_mut("T1").expect("task").status = status;
            let open = snapshot(&state, NOW);
            assert!(open.asks.is_empty(), "{status:?} has no open ask");
            assert!(open.needs.is_empty(), "{status:?} has no needs-you card");
        }
    }

    #[test]
    fn a_task_that_landed_through_a_pull_request_carries_it() {
        // The task PR card reads this and nothing else: a number, a state and a
        // link. A task that landed locally has none, and the board must be able
        // to tell that apart from "a pull request nobody opened yet".
        let mut state = run_with_a_reported_commit();
        let pr = shprd_core::state::PrInfo {
            number: 12,
            url: "https://example.invalid/pr/12".to_string(),
            head: "shprd/r1/T1".to_string(),
            approved_head: None,
            merged: false,
        };
        state.task_mut("T1").expect("the fixture's task").pr = Some(pr);
        let open = snapshot(&state, NOW);
        let task = &open.tasks[0];
        let carried = task.pr.as_ref().expect("the pull request is carried");
        assert_eq!(carried.number, 12);
        assert_eq!(carried.state, crate::dto::PrStateDto::Open);
        assert_eq!(carried.url, "https://example.invalid/pr/12");
        assert!(!carried.approved, "nothing approved it yet");

        let merged = state
            .task_mut("T1")
            .expect("the fixture's task")
            .pr
            .as_mut()
            .expect("the pull request");
        merged.merged = true;
        merged.approved_head = Some("abc1234".to_string());
        let landed = snapshot(&state, NOW);
        let carried = landed.tasks[0].pr.as_ref().expect("still carried");
        assert_eq!(carried.state, crate::dto::PrStateDto::Merged);
        assert!(carried.approved);

        // A local landing opens no pull request at all.
        state.task_mut("T1").expect("the fixture's task").pr = None;
        let local = snapshot(&state, NOW);
        assert!(local.tasks[0].pr.is_none());
    }

    /// [`run_with_a_reported_commit`] with passing checks and an independent
    /// review whose diff ended at `abc1234`: ready to land there.
    fn run_ready_at_abc1234(run_id: &str) -> RunState {
        let mut state = run_with_a_reported_commit();
        let mut events = Vec::new();
        for (seq, kind) in [
            (
                5,
                EventKind::ReviewRequested {
                    task: "T1".to_string(),
                    attempt: 1,
                    reviewer: "codex".to_string(),
                    degraded: false,
                    note: None,
                    head: Some("abc1234".to_string()),
                },
            ),
            (
                6,
                EventKind::GatePassed {
                    task: "T1".to_string(),
                    attempt: 1,
                    gate: shprd_core::gate::REVIEW_GATE.to_string(),
                    findings: Vec::new(),
                    source: Some(shprd_core::event::ReviewSource {
                        reviewer: "codex".to_string(),
                        findings_sha256: "0".repeat(64),
                        request_seq: 5,
                    }),
                },
            ),
        ] {
            events.push(Event {
                seq,
                at_ms: NOW,
                actor: Actor::Engine,
                kind,
            });
        }
        state
            .task_mut("T1")
            .and_then(|task| task.attempts.last_mut())
            .and_then(|attempt| attempt.report.as_mut())
            .expect("a report")
            .checks
            .push(shprd_core::event::CheckReport::passed(
                "tests",
                "cargo test",
            ));
        for event in &events {
            state.apply(event).expect("the review folds");
        }
        state.run.as_mut().expect("run").run_id = run_id.to_string();
        state.task_mut("T1").expect("task").approved_head = Some("abc1234".to_string());
        state.task_mut("T1").expect("task").pr = Some(shprd_core::state::PrInfo {
            number: 12,
            url: "https://example.invalid/pr/12".to_string(),
            head: "shprd/r1/T1".to_string(),
            approved_head: Some("abc1234".to_string()),
            merged: false,
        });
        state
    }

    #[test]
    fn the_card_is_approved_only_at_the_tip_the_last_pass_read() {
        let state = run_ready_at_abc1234("r-tip-test");
        assert!(shprd_core::rules::ready_to_land(&state.tasks["T1"]).is_ok());
        // A restart: no pass has read the tip, so nothing reads as approved.
        let card = snapshot(&state, NOW);
        assert!(!card.tasks[0].pr.as_ref().expect("pr").approved);
        // The tip moved past the reviewed and approved commit: not approved,
        // whatever head the pull request shows.
        let mut facts = shprd_core::tick::Facts::default();
        facts.tips.insert("T1".to_string(), "fff9999".to_string());
        facts.prs.insert(
            "T1".to_string(),
            shprd_core::tick::PrFacts {
                head: Some("abc1234".to_string()),
                ..Default::default()
            },
        );
        super::remember_facts(&state, &facts);
        let card = snapshot(&state, NOW);
        assert!(
            !card.tasks[0].pr.as_ref().expect("pr").approved,
            "the tip moved past the approved commit"
        );
        // At the reviewed, approved tip it is approved.
        facts.tips.insert("T1".to_string(), "abc1234".to_string());
        super::remember_facts(&state, &facts);
        let card = snapshot(&state, NOW);
        assert!(card.tasks[0].pr.as_ref().expect("pr").approved);
    }

    #[test]
    fn needs_you_is_one_list_with_its_count() {
        use crate::dto::{CardKindDto, NeedDto, NeedsYouKindDto};
        let mut snap = snapshot(&run_with_a_task(), NOW);
        let need =
            |seq: u64, key: &str, for_you: bool, kind: CardKindDto, task: Option<&str>| NeedDto {
                task: task.map(str::to_string),
                body: format!("run-wide {seq}"),
                default_action: String::new(),
                seq,
                kind,
                actions: vec![],
                key: key.to_string(),
                for_you,
            };
        snap.needs = vec![
            need(1, "k", true, CardKindDto::Decision, None),
            // The same key: one row.
            need(2, "k", true, CardKindDto::Decision, None),
            // Not the person's, a notice, a task's: no run-wide row.
            need(3, "o", false, CardKindDto::Decision, None),
            need(4, "n", true, CardKindDto::Notice, None),
            need(5, "t", true, CardKindDto::Decision, Some("T1")),
        ];
        crate::snapshot::apply_needs_you(&mut snap);
        let list = snap.needs_you.clone().expect("a list");
        // The count is the rows the person has to act on: the badge cannot say 1
        // beside an empty list, and an empty list says 0.
        assert_eq!(list.count as usize, list.items.len());
        assert_eq!(list.items.len(), 1);
        assert_eq!(list.items[0].kind, NeedsYouKindDto::RunWide);

        snap.needs.clear();
        crate::snapshot::apply_needs_you(&mut snap);
        assert_eq!(snap.needs_you.expect("a list").count, 0);
    }

    #[test]
    fn a_task_card_is_for_you_exactly_when_the_list_has_its_row() {
        use crate::dto::{CardKindDto, NeedDto};
        let mut snap = snapshot(&run_with_a_task(), NOW);
        let id = snap.tasks[0].id.clone();
        snap.tasks[0].derived.status = DerivedStatusDto::Working;
        snap.tasks[0].derived.for_you = false;
        let need = |seq: u64, task: Option<&str>| NeedDto {
            task: task.map(str::to_string),
            body: format!("card {seq}"),
            default_action: String::new(),
            seq,
            kind: CardKindDto::Decision,
            actions: vec![],
            key: format!("k{seq}"),
            // The builder marks every task card for you.
            for_you: true,
        };
        snap.needs = vec![need(1, Some(&id)), need(2, None)];
        crate::snapshot::apply_needs_you(&mut snap);
        let list = snap.needs_you.clone().expect("a list");
        // An operational task card has no row, so it is not for you.
        assert!(!snap.needs[0].for_you);
        let for_you = snap.needs.iter().filter(|n| n.for_you).count();
        assert_eq!(for_you, list.items.len());
        assert_eq!(for_you as u32, list.count);

        // A task that reads Needs you for the person has a row, and its card follows.
        snap.tasks[0].derived.status = DerivedStatusDto::NeedsYou;
        snap.tasks[0].derived.for_you = true;
        snap.needs[0].for_you = true;
        crate::snapshot::apply_needs_you(&mut snap);
        let list = snap.needs_you.clone().expect("a list");
        assert!(snap.needs[0].for_you);
        let for_you = snap.needs.iter().filter(|n| n.for_you).count();
        assert_eq!(for_you, list.items.len());
        assert_eq!(for_you as u32, list.count);
    }

    #[test]
    fn a_landed_task_keeps_no_needs_you_card() {
        // The M9 gate found `/api/state` still listing the escalation that held a
        // task back after the task had landed: a board reading `needs` would ask
        // a person to approve work that is already in.
        let mut state = run_with_a_task();
        std::sync::Arc::make_mut(&mut state.escalations).push(shprd_core::state::Escalation {
            task: Some("T1".to_string()),
            body: "T1 is ready to land: run `shprd approve T1`".to_string(),
            default_action: "wait for a human to approve T1".to_string(),
            seq: 3,
            by_agent: false,
            at_ms: 0,
        });
        let open = snapshot(&state, NOW);
        assert_eq!(open.needs.len(), 1, "the task still waits on a person");

        // Landing the task resolves it: nothing is left to decide.
        state.task_mut("T1").expect("the fixture's task").status =
            shprd_core::state::TaskStatus::Integrated;
        let landed = snapshot(&state, NOW);
        assert!(
            landed.needs.is_empty(),
            "a landed task needs nobody: {:?}",
            landed.needs
        );

        // A run-wide escalation is not a task's, so it stays.
        std::sync::Arc::make_mut(&mut state.escalations).push(shprd_core::state::Escalation {
            task: None,
            body: "the orchestrator is waiting on its own prompt".to_string(),
            default_action: "answer it in its tab".to_string(),
            seq: 4,
            by_agent: false,
            at_ms: 0,
        });
        let run_wide = snapshot(&state, NOW);
        assert_eq!(run_wide.needs.len(), 1, "{:?}", run_wide.needs);
        assert!(run_wide.needs[0].task.is_none());
    }

    #[test]
    fn a_failed_review_waiting_for_a_slot_reads_going_back_not_needs_you() {
        use shprd_core::event::{Finding, Severity};
        // A handed-in attempt whose review failed, one round of the allowance used.
        let mut events = task_events();
        events.extend(
            [
                (
                    3,
                    EventKind::Spawned {
                        task: "T1".to_string(),
                        attempt: 1,
                        agent: "claude".to_string(),
                        model: None,
                        worktree: "/wt".to_string(),
                        branch: "b".to_string(),
                    },
                ),
                (
                    4,
                    EventKind::Reported {
                        task: "T1".to_string(),
                        attempt: 1,
                        status: shprd_core::event::ReportStatus::Completed,
                        summary: "done".to_string(),
                        tests: Vec::new(),
                        checks: Vec::new(),
                        changed_paths: Vec::new(),
                        commit: Some("abc1234".to_string()),
                        skills_used: Vec::new(),
                        proofs: Vec::new(),
                    },
                ),
                (
                    5,
                    EventKind::GateFailed {
                        task: "T1".to_string(),
                        attempt: 1,
                        gate: shprd_core::gate::REVIEW_GATE.to_string(),
                        findings: vec![Finding {
                            severity: Severity::Major,
                            title: "shprd test finding".to_string(),
                            location: None,
                            detail: String::new(),
                        }],
                        source: None,
                    },
                ),
            ]
            .map(|(seq, kind)| Event {
                seq,
                at_ms: NOW,
                actor: Actor::Engine,
                kind,
            }),
        );
        let state = RunState::fold(&events).expect("the fixture log folds");
        assert_eq!(
            state.tasks["T1"].status,
            shprd_core::state::TaskStatus::Failed
        );
        let mut snap = snapshot(&state, NOW);
        assert_eq!(snap.tasks[0].derived.status, DerivedStatusDto::NeedsYou);
        let config = shprd_core::config::from_layers(&[]);
        super::apply_going_back(&mut snap, &state, &config);
        let derived = &snap.tasks[0].derived;
        assert_eq!(derived.status, DerivedStatusDto::Queued);
        assert_eq!(
            derived.reason.as_deref(),
            Some("Going back: waiting for a free slot")
        );
        assert!(!derived.for_you && derived.need.is_none());
    }

    /// SHP-30's case: a queued task with an open `propose drop` card.
    fn queued_with_a_drop_proposal() -> RunState {
        with(vec![EventKind::AskRaised {
            task: "T1".to_string(),
            ask: "propose-drop-1".to_string(),
            ask_kind: shprd_core::ask::AskKind::Question,
            text: "T1: run `drop`?\nreason: stuck".to_string(),
            options: vec!["confirm drop".to_string(), "leave it".to_string()],
            created_at_ms: NOW,
            expires_at_ms: None,
        }])
    }

    #[test]
    fn a_proposal_on_a_queued_task_is_for_you_even_when_the_start_queue_holds_it() {
        let state = queued_with_a_drop_proposal();
        assert_eq!(
            state.tasks["T1"].status,
            shprd_core::state::TaskStatus::Queued
        );
        let mut snap = snapshot(&state, NOW);
        // The start queue and the going-back pass read a task Queued, hiding the card.
        snap.tasks[0].derived.status = DerivedStatusDto::Queued;
        snap.tasks[0].derived.need = None;
        snap.tasks[0].derived.for_you = false;
        crate::snapshot::apply_proposals(&mut snap);
        let derived = &snap.tasks[0].derived;
        assert_eq!(derived.status, DerivedStatusDto::NeedsYou);
        assert!(derived.for_you);
        assert_eq!(derived.reason.as_deref(), Some("T1: run `drop`?"));
        crate::snapshot::apply_row_action(&mut snap);
        crate::snapshot::apply_needs_you(&mut snap);
        let list = snap.needs_you.expect("a list");
        assert_eq!(list.count, 1);
        assert_eq!(list.items[0].task.as_deref(), Some("T1"));
    }

    #[test]
    fn a_proposal_on_a_landed_or_dropped_task_changes_nothing() {
        let mut snap = snapshot(&queued_with_a_drop_proposal(), NOW);
        snap.tasks[0].status = crate::dto::TaskStatusDto::Dropped;
        snap.tasks[0].derived.status = DerivedStatusDto::Done;
        snap.tasks[0].derived.for_you = false;
        crate::snapshot::apply_proposals(&mut snap);
        assert_eq!(snap.tasks[0].derived.status, DerivedStatusDto::Done);
    }

    #[test]
    fn a_ready_task_whose_accept_is_recorded_is_never_asked_to_accept_again() {
        let mut snap = snapshot(&run_with_a_task(), NOW);
        snap.tasks[0].derived.status = DerivedStatusDto::Ready;
        snap.tasks[0].accept_blocked = None;
        let mut waits = LandWaits::default();
        // The land step still reads the person's (a tip it could not match), but
        // the Accept is on the log.
        waits.person.insert("T1".to_string());
        waits.accepted.insert("T1".to_string());
        crate::snapshot::apply_landing(&mut snap, &waits);
        let task = &snap.tasks[0];
        assert_eq!(task.derived.status, DerivedStatusDto::Merging);
        assert_eq!(
            task.derived.reason.as_deref(),
            Some(super::ACCEPTED_WAITING)
        );
        assert!(!task.derived.for_you && !task.awaits_accept);
        crate::snapshot::apply_row_action(&mut snap);
        assert_eq!(snap.tasks[0].row_action, crate::dto::RowActionDto::Review);
    }

    #[test]
    fn a_failed_task_with_a_queued_retry_reads_queued() {
        let mut state = run_with_a_task();
        state.task_mut("T1").expect("task").status = shprd_core::state::TaskStatus::Failed;
        let mut snap = snapshot(&state, NOW);
        assert_eq!(snap.tasks[0].derived.status, DerivedStatusDto::NeedsYou);
        super::apply_start_queue(&mut snap, &[String::from("T1")]);
        let derived = &snap.tasks[0].derived;
        assert_eq!(derived.status, DerivedStatusDto::Queued);
        assert!(!derived.for_you && derived.need.is_none());
        let mut other = snapshot(&state, NOW);
        super::apply_start_queue(&mut other, &[String::from("T9")]);
        assert_eq!(other.tasks[0].derived.status, DerivedStatusDto::NeedsYou);
    }

    #[test]
    fn a_card_about_an_attempt_a_newer_one_replaced_is_history() {
        // A review that spent its rounds raises a card naming its attempt. Once
        // a newer attempt exists — a person's "retry", or a spawn by hand — the
        // failure it named has been answered, so both its lists drop it.
        let mut state = run_with_a_task();
        state
            .task_mut("T1")
            .expect("the fixture's task")
            .attempts
            .push(shprd_core::state::Attempt {
                n: 1,
                agent: String::from("claude"),
                model: None,
                worktree: String::from("/wt/T1"),
                branch: String::from("shprd/r1/T1"),
                spawn_seq: Some(1),
                stopped: false,
                reopened: false,
                clash_fix: None,
                report: None,
                gates: Vec::new(),
                reviews: Vec::new(),
            });
        let body = shprd_core::gate::rounds_spent_body(
            state.tasks.get("T1").expect("the fixture's task"),
            1,
            2,
            2,
        );
        std::sync::Arc::make_mut(&mut state.escalations).push(shprd_core::state::Escalation {
            task: Some("T1".to_string()),
            body: body.clone(),
            default_action: String::from("retry, take it, or drop it"),
            seq: 3,
            by_agent: false,
            at_ms: 0,
        });
        std::sync::Arc::make_mut(&mut state.asks).insert(
            ("T1".to_string(), shprd_core::gate::rounds_spent_ask(1)),
            AskRecord {
                id: shprd_core::gate::rounds_spent_ask(1),
                task: String::from("T1"),
                kind: AskKind::Question,
                text: body,
                options: shprd_core::gate::ROUNDS_SPENT_OPTIONS
                    .iter()
                    .map(|choice| (*choice).to_string())
                    .collect(),
                created_at_ms: 1_000,
                expires_at_ms: None,
                raised_seq: 4,
                answer: None,
            },
        );
        let waiting = snapshot(&state, NOW);
        assert_eq!(waiting.needs.len(), 1, "{:?}", waiting.needs);
        assert_eq!(waiting.asks.len(), 1, "{:?}", waiting.asks);

        // A newer attempt answers both: the card is about attempt 1, and the
        // task is on attempt 2.
        state
            .task_mut("T1")
            .expect("the fixture's task")
            .attempts
            .push(shprd_core::state::Attempt {
                n: 2,
                agent: String::from("claude"),
                model: None,
                worktree: String::from("/wt/T1"),
                branch: String::from("shprd/r1/T1"),
                spawn_seq: Some(6),
                stopped: false,
                reopened: false,
                clash_fix: None,
                report: None,
                gates: Vec::new(),
                reviews: Vec::new(),
            });
        let answered = snapshot(&state, NOW);
        assert!(answered.needs.is_empty(), "{:?}", answered.needs);
        assert!(answered.asks.is_empty(), "{:?}", answered.asks);
        // `GET /api/asks` lists through the same function (S7), so it drops the
        // card too and the two endpoints cannot disagree.
        assert!(super::open_asks(&state, NOW).is_empty());
    }

    #[test]
    fn a_card_about_a_send_back_that_did_not_start_is_history_too() {
        // A card raised because a failed attempt could not be sent back names
        // that attempt as well, so the same rule drops it once a newer attempt
        // has answered it.
        let mut state = run_with_a_task();
        state
            .task_mut("T1")
            .expect("the fixture's task")
            .attempts
            .push(shprd_core::state::Attempt {
                n: 1,
                agent: String::from("claude"),
                model: None,
                worktree: String::from("/wt/T1"),
                branch: String::from("shprd/r1/T1"),
                spawn_seq: Some(1),
                stopped: false,
                reopened: false,
                clash_fix: None,
                report: None,
                gates: Vec::new(),
                reviews: Vec::new(),
            });
        std::sync::Arc::make_mut(&mut state.escalations).push(shprd_core::state::Escalation {
            task: Some("T1".to_string()),
            body: format!(
                "{}no workspace",
                shprd_core::gate::send_back_failure_prefix("T1", 1)
            ),
            default_action: String::from("spawn it by hand"),
            seq: 3,
            by_agent: false,
            at_ms: 0,
        });
        let waiting = snapshot(&state, NOW);
        assert_eq!(waiting.needs.len(), 1, "{:?}", waiting.needs);

        state
            .task_mut("T1")
            .expect("the fixture's task")
            .attempts
            .push(shprd_core::state::Attempt {
                n: 2,
                agent: String::from("claude"),
                model: None,
                worktree: String::from("/wt/T1"),
                branch: String::from("shprd/r1/T1"),
                spawn_seq: Some(6),
                stopped: false,
                reopened: false,
                clash_fix: None,
                report: None,
                gates: Vec::new(),
                reviews: Vec::new(),
            });
        let answered = snapshot(&state, NOW);
        assert!(answered.needs.is_empty(), "{:?}", answered.needs);
    }

    #[test]
    fn an_answered_card_names_the_verb_and_leaves_the_ask_list() {
        // Bug 1 of gate run #4: answering a spent-review card with `drop it`
        // consumed the ask, and the card stayed on `needs` pointing at it, so
        // every click on the card was refused. The card now says the verb the
        // answer leaves, and it stops needing a person once that verb's record
        // is in the log.
        let mut state = run_with_a_task();
        state
            .task_mut("T1")
            .expect("the fixture's task")
            .attempts
            .push(shprd_core::state::Attempt {
                n: 1,
                agent: String::from("claude"),
                model: None,
                worktree: String::from("/wt/T1"),
                branch: String::from("shprd/r1/T1"),
                spawn_seq: Some(1),
                stopped: false,
                reopened: false,
                clash_fix: None,
                report: None,
                gates: vec![shprd_core::state::GateResult {
                    gate: String::from(shprd_core::gate::REVIEW_GATE),
                    passed: false,
                    findings: vec![shprd_core::event::Finding {
                        severity: shprd_core::event::Severity::Major,
                        title: String::from("No evidence that test_calc.py still passes"),
                        location: None,
                        detail: String::new(),
                    }],
                    source: None,
                    seq: 3,
                }],
                reviews: Vec::new(),
            });
        let body = shprd_core::gate::rounds_spent_body(
            state.tasks.get("T1").expect("the fixture's task"),
            1,
            1,
            1,
        );
        std::sync::Arc::make_mut(&mut state.escalations).push(shprd_core::state::Escalation {
            task: Some("T1".to_string()),
            body: body.clone(),
            default_action: String::from(shprd_core::gate::ESCALATION_ACTION),
            seq: 4,
            by_agent: false,
            at_ms: 0,
        });
        std::sync::Arc::make_mut(&mut state.asks).insert(
            ("T1".to_string(), shprd_core::gate::rounds_spent_ask(1)),
            AskRecord {
                id: shprd_core::gate::rounds_spent_ask(1),
                task: String::from("T1"),
                kind: AskKind::Question,
                text: body,
                options: shprd_core::gate::ROUNDS_SPENT_OPTIONS
                    .iter()
                    .map(|choice| (*choice).to_string())
                    .collect(),
                created_at_ms: 1_000,
                expires_at_ms: None,
                raised_seq: 5,
                answer: Some(AskAnswerRecord {
                    text: String::from("drop it"),
                    seq: 6,
                }),
            },
        );

        let answered = snapshot(&state, NOW);
        assert_eq!(answered.needs.len(), 1, "{:?}", answered.needs);
        let card = &answered.needs[0];
        assert!(!card.body.contains("answer the card"), "{}", card.body);
        assert!(
            card.body.contains("you answered `drop it`"),
            "{}",
            card.body
        );
        assert!(!card.body.contains("shprd "), "{}", card.body);
        assert!(
            answered.asks.is_empty(),
            "the ask was consumed by the answer: {:?}",
            answered.asks
        );

        // Dropping it is the verb the card named: once it is in the log there
        // is nothing left to ask.
        state.task_mut("T1").expect("the fixture's task").status =
            shprd_core::state::TaskStatus::Dropped;
        let dropped = snapshot(&state, NOW);
        assert!(dropped.needs.is_empty(), "{:?}", dropped.needs);
    }

    #[test]
    fn a_task_with_an_open_card_reads_needs_you_on_the_board_too() {
        // Bug 4 of gate run #4: the row said Working while the card sat in
        // `needs`. The derived word and the card now come from one place.
        let mut state = run_with_a_task();
        std::sync::Arc::make_mut(&mut state.escalations).push(shprd_core::state::Escalation {
            task: Some("T1".to_string()),
            body: String::from("T1: the engine's review did not start: no workspace yet"),
            default_action: String::from("create the workspace"),
            seq: 3,
            by_agent: false,
            at_ms: 0,
        });
        let board = snapshot(&state, NOW);
        assert_eq!(board.needs.len(), 1, "{:?}", board.needs);
        let row = board
            .tasks
            .iter()
            .find(|task| task.id == "T1")
            .expect("T1's row");
        assert_eq!(
            row.derived.status,
            DerivedStatusDto::NeedsYou,
            "{:?}",
            row.derived
        );
        assert_eq!(row.derived.need, Some(NeedKindDto::Attention));
    }

    #[test]
    fn a_timed_out_ask_is_not_in_the_snapshot() {
        // The endpoint lists what is still open at the moment it is read, so a
        // hook that timed out must drop out here just as it does from
        // `GET /api/asks` — otherwise a card would offer an ask that answers
        // with `Expired`.
        let mut state = RunState::default();
        std::sync::Arc::make_mut(&mut state.asks).insert(
            ("T1".to_string(), "open".to_string()),
            record("open", None, None),
        );
        std::sync::Arc::make_mut(&mut state.asks).insert(
            ("T1".to_string(), "expired".to_string()),
            record("expired", Some(5_000), None),
        );
        std::sync::Arc::make_mut(&mut state.asks).insert(
            ("T1".to_string(), "answered".to_string()),
            record("answered", None, Some("allow")),
        );
        let snap = snapshot(&state, 6_000);
        let ids: Vec<&str> = snap.asks.iter().map(|ask| ask.id.as_str()).collect();
        assert_eq!(ids, vec!["open"]);
    }

    #[test]
    fn an_open_ask_makes_the_tasks_derived_word_needs_you() {
        // The bug the M9 gate found: `GET /api/state` carried no derived word,
        // so a card an agent was waiting on was invisible on the board.
        let mut state = run_with_a_task();
        let before = snapshot(&state, NOW);
        assert_eq!(before.tasks[0].derived.status, DerivedStatusDto::ToDo);
        assert_eq!(before.tasks[0].derived.need, None);
        assert_eq!(
            before.tasks[0].status,
            TaskStatusDto::Queued,
            "the stored state stays its own field"
        );

        std::sync::Arc::make_mut(&mut state.asks).insert(
            ("T1".to_string(), "ask-1".to_string()),
            record("ask-1", None, None),
        );
        let open = snapshot(&state, NOW);
        assert_eq!(open.tasks[0].derived.status, DerivedStatusDto::NeedsYou);
        assert_eq!(open.tasks[0].derived.need, Some(NeedKindDto::Asks));
        assert_eq!(
            open.tasks[0].derived.reason.as_deref(),
            Some("Run: cargo test")
        );

        // The answer takes it back out.
        std::sync::Arc::make_mut(&mut state.asks).insert(
            ("T1".to_string(), "ask-1".to_string()),
            record("ask-1", None, Some("allow")),
        );
        let answered = snapshot(&state, NOW);
        assert_eq!(answered.tasks[0].derived.status, DerivedStatusDto::ToDo);
        assert_eq!(answered.tasks[0].derived.need, None);
    }

    #[test]
    fn a_working_task_is_not_called_stopped_by_the_board() {
        // The snapshot reads the log alone and has no terminal to look at, so
        // it must not turn "no overlay" into "no agent left".
        let events = vec![
            Event {
                seq: 1,
                at_ms: NOW,
                actor: Actor::Engine,
                kind: EventKind::RunStarted {
                    run_id: "r1".to_string(),
                    repo: "/repo/shprd".to_string(),
                    base_branch: "main".to_string(),
                    integration_branch: "integration/m9".to_string(),
                },
            },
            Event {
                seq: 2,
                at_ms: NOW,
                actor: Actor::Engine,
                kind: EventKind::TaskAdded {
                    task: "T1".to_string(),
                    title: "a task".to_string(),
                    scope: vec!["a.txt".to_string()],
                    acceptance: vec!["it works".to_string()],
                    tags: Vec::new(),
                    skills: Vec::new(),
                    deps: Vec::new(),
                },
            },
            Event {
                seq: 3,
                at_ms: NOW,
                actor: Actor::Engine,
                kind: EventKind::Spawned {
                    task: "T1".to_string(),
                    attempt: 1,
                    agent: "claude".to_string(),
                    model: None,
                    worktree: "/wt/T1".to_string(),
                    branch: "shprd/r1/T1".to_string(),
                },
            },
        ];
        let state = RunState::fold(&events).expect("the fixture log folds");
        let snap = snapshot(&state, NOW);
        assert_eq!(snap.tasks[0].derived.status, DerivedStatusDto::Working);
        assert_eq!(snap.tasks[0].derived.need, None);
    }

    /// The fixture's log with `more` appended after it.
    fn with(more: Vec<EventKind>) -> RunState {
        let mut events = task_events();
        for (at, kind) in more.into_iter().enumerate() {
            events.push(Event {
                seq: 3 + at as u64,
                at_ms: NOW,
                actor: Actor::Engine,
                kind,
            });
        }
        RunState::fold(&events).expect("the fixture log folds")
    }

    struct FakeForge(Option<shprd_git::forge::PrLook>);

    impl shprd_git::forge::Forge for FakeForge {
        fn find_open(
            &self,
            _head: &str,
        ) -> Result<Option<shprd_git::forge::Pr>, shprd_git::forge::ForgeError> {
            Ok(None)
        }
        fn create(
            &self,
            _base: &str,
            _head: &str,
            _title: &str,
            _body_file: &std::path::Path,
        ) -> Result<shprd_git::forge::Pr, shprd_git::forge::ForgeError> {
            unreachable!("not used")
        }
        fn edit_body(
            &self,
            _n: u64,
            _f: &std::path::Path,
        ) -> Result<(), shprd_git::forge::ForgeError> {
            unreachable!("not used")
        }
        fn status(
            &self,
            _n: u64,
        ) -> Result<shprd_git::forge::PrStatus, shprd_git::forge::ForgeError> {
            unreachable!("not used")
        }
        fn merge(&self, _n: u64, _s: &str) -> Result<(), shprd_git::forge::ForgeError> {
            unreachable!("not used")
        }
        fn newest(
            &self,
            _head: &str,
        ) -> Result<Option<shprd_git::forge::PrLook>, shprd_git::forge::ForgeError> {
            Ok(self.0.clone())
        }
    }

    fn release() -> shprd_core::settings::Release {
        shprd_core::settings::Release {
            target: String::new(),
            sync: shprd_core::settings::SyncStrategy::Merge,
            checks: Vec::new(),
        }
    }

    /// A forge with one open pull request whose merge state and checks are set.
    struct GatedForge {
        mergeable: Option<bool>,
        checks: Option<bool>,
        failing: Vec<String>,
    }

    impl shprd_git::forge::Forge for GatedForge {
        fn find_open(
            &self,
            head: &str,
        ) -> Result<Option<shprd_git::forge::Pr>, shprd_git::forge::ForgeError> {
            Ok(Some(shprd_git::forge::Pr {
                number: 7,
                url: "https://forge/pr/7".into(),
                head: head.into(),
            }))
        }
        fn newest(
            &self,
            _head: &str,
        ) -> Result<Option<shprd_git::forge::PrLook>, shprd_git::forge::ForgeError> {
            Ok(Some(shprd_git::forge::PrLook {
                url: "https://forge/pr/7".into(),
                open: true,
            }))
        }
        fn create(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &std::path::Path,
        ) -> Result<shprd_git::forge::Pr, shprd_git::forge::ForgeError> {
            unreachable!()
        }
        fn edit_body(
            &self,
            _: u64,
            _: &std::path::Path,
        ) -> Result<(), shprd_git::forge::ForgeError> {
            Ok(())
        }
        fn status(
            &self,
            _: u64,
        ) -> Result<shprd_git::forge::PrStatus, shprd_git::forge::ForgeError> {
            Ok(shprd_git::forge::PrStatus {
                approved: false,
                checks_passed: self.checks,
                merged: false,
                head_sha: "feed123".into(),
                checks_detail: Default::default(),
            })
        }
        fn merge(&self, _: u64, _: &str) -> Result<(), shprd_git::forge::ForgeError> {
            Ok(())
        }
        fn mergeable(&self, _: u64) -> Result<Option<bool>, shprd_git::forge::ForgeError> {
            Ok(self.mergeable)
        }
        fn failing_checks(&self, _: u64) -> Result<Vec<String>, shprd_git::forge::ForgeError> {
            Ok(self.failing.clone())
        }
    }

    #[test]
    fn the_integration_pr_card_needs_a_clean_green_pull_request() {
        let dir = tempfile::tempdir().expect("dir");
        let git = shprd_git::git::Git::new(dir.path());
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "a",
            ],
            vec!["checkout", "-q", "-b", "integration/x"],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "b",
            ],
        ] {
            git.run(&args).expect("git");
        }
        let release = release();
        let judge = |mergeable, checks, failing: &[&str]| {
            let forge = GatedForge {
                mergeable,
                checks,
                failing: failing.iter().map(|s| s.to_string()).collect(),
            };
            judge_integration_pr(dir.path(), "main", "integration/x", &release, &forge)
        };
        assert_eq!(
            judge(Some(true), Some(true), &[]),
            PrVerdict::Open {
                url: Some("https://forge/pr/7".into()),
                head: Some("feed123".into())
            },
            "clean and green shows the card at its head"
        );
        assert_eq!(
            judge(Some(false), Some(true), &[]),
            PrVerdict::Held,
            "conflicts"
        );
        assert_eq!(
            judge(Some(true), Some(false), &["lint"]),
            PrVerdict::Held,
            "red"
        );
        assert_eq!(
            judge(Some(true), None, &[]),
            PrVerdict::Held,
            "still running"
        );
    }

    #[test]
    fn configured_checks_decide_which_failures_hold_the_card() {
        let dir = tempfile::tempdir().expect("dir");
        let git = shprd_git::git::Git::new(dir.path());
        let commit = ["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q"]
            .into_iter()
            .chain(["--allow-empty", "-m"]);
        git.run(&["init", "-q", "-b", "main"]).expect("git");
        git.run(&commit.clone().chain(["a"]).collect::<Vec<_>>())
            .expect("git");
        git.run(&["checkout", "-q", "-b", "integration/x"])
            .expect("git");
        git.run(&commit.chain(["b"]).collect::<Vec<_>>())
            .expect("git");
        let mut release = release();
        release.checks = vec!["lint".into()];
        let judge = |failing: &[&str]| {
            let forge = GatedForge {
                mergeable: Some(true),
                checks: Some(false),
                failing: failing.iter().map(|s| s.to_string()).collect(),
            };
            judge_integration_pr(dir.path(), "main", "integration/x", &release, &forge)
        };
        assert!(
            matches!(judge(&["docs"]), PrVerdict::Open { .. }),
            "a red job outside release.checks does not hide the card"
        );
        assert_eq!(
            judge(&["docs", "lint"]),
            PrVerdict::Held,
            "a red required check hides it"
        );
    }

    /// A forge whose pull request head moves with a shared cell.
    struct MovingForge(std::cell::RefCell<String>, std::cell::Cell<bool>);

    impl shprd_git::forge::Forge for MovingForge {
        fn find_open(
            &self,
            head: &str,
        ) -> Result<Option<shprd_git::forge::Pr>, shprd_git::forge::ForgeError> {
            Ok(Some(shprd_git::forge::Pr {
                number: 7,
                url: "https://forge/pr/7".into(),
                head: head.into(),
            }))
        }
        fn newest(
            &self,
            _head: &str,
        ) -> Result<Option<shprd_git::forge::PrLook>, shprd_git::forge::ForgeError> {
            Ok(Some(shprd_git::forge::PrLook {
                url: "https://forge/pr/7".into(),
                open: true,
            }))
        }
        fn create(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &std::path::Path,
        ) -> Result<shprd_git::forge::Pr, shprd_git::forge::ForgeError> {
            unreachable!()
        }
        fn edit_body(
            &self,
            _: u64,
            _: &std::path::Path,
        ) -> Result<(), shprd_git::forge::ForgeError> {
            Ok(())
        }
        fn status(
            &self,
            _: u64,
        ) -> Result<shprd_git::forge::PrStatus, shprd_git::forge::ForgeError> {
            Ok(shprd_git::forge::PrStatus {
                approved: false,
                checks_passed: Some(true),
                merged: false,
                head_sha: self.0.borrow().clone(),
                checks_detail: Default::default(),
            })
        }
        fn merge(&self, _: u64, _: &str) -> Result<(), shprd_git::forge::ForgeError> {
            Ok(())
        }
        fn mergeable(&self, _: u64) -> Result<Option<bool>, shprd_git::forge::ForgeError> {
            Ok(Some(self.1.get()))
        }
    }

    #[test]
    fn a_cached_verdict_does_not_outlive_a_new_pull_request_head() {
        let dir = tempfile::tempdir().expect("dir");
        let git = shprd_git::git::Git::new(dir.path());
        let commit = |m: &str| {
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                m,
            ]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>()
        };
        git.run(&["init", "-q", "-b", "main"]).expect("git");
        git.run(&commit("a").iter().map(String::as_str).collect::<Vec<_>>())
            .expect("git");
        git.run(&["checkout", "-q", "-b", "integration/cache"])
            .expect("git");
        git.run(&commit("b").iter().map(String::as_str).collect::<Vec<_>>())
            .expect("git");
        let forge = MovingForge(std::cell::RefCell::new("aaa111".into()), true.into());
        let release = release();
        let mut snap = snapshot(&run_with_a_task(), NOW);
        let shown = |snap: &mut crate::dto::SnapshotDto| {
            snap.integration_pr = Some(crate::dto::IntegrationPrDto {
                base: "main".into(),
                branch: "integration/cache".into(),
                landed: 1,
                url: None,
                head: None,
                summary: Default::default(),
            });
            crate::snapshot::settle_integration_pr(snap, dir.path(), &release, &forge);
            snap.integration_pr.as_ref().and_then(|p| p.head.clone())
        };
        assert_eq!(shown(&mut snap).as_deref(), Some("aaa111"));
        *forge.0.borrow_mut() = "bbb222".into();
        assert_eq!(
            shown(&mut snap).as_deref(),
            Some("bbb222"),
            "a new head is checked again, not served from the cache"
        );
    }

    /// A forge that answers like `MovingForge` until it is taken down, then
    /// fails every question the way a spent rate limit does.
    struct FlakyForge(MovingForge, std::cell::Cell<bool>);

    impl FlakyForge {
        fn err<T>(&self) -> Result<T, shprd_git::forge::ForgeError> {
            Err(shprd_git::forge::ForgeError::Failed {
                args: vec!["pr".into()],
                code: Some(1),
                stderr: "GraphQL: API rate limit already exceeded".into(),
            })
        }
    }

    impl shprd_git::forge::Forge for FlakyForge {
        fn find_open(
            &self,
            head: &str,
        ) -> Result<Option<shprd_git::forge::Pr>, shprd_git::forge::ForgeError> {
            if self.1.get() {
                self.err()
            } else {
                self.0.find_open(head)
            }
        }
        fn newest(
            &self,
            head: &str,
        ) -> Result<Option<shprd_git::forge::PrLook>, shprd_git::forge::ForgeError> {
            if self.1.get() {
                self.err()
            } else {
                self.0.newest(head)
            }
        }
        fn create(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &std::path::Path,
        ) -> Result<shprd_git::forge::Pr, shprd_git::forge::ForgeError> {
            unreachable!()
        }
        fn edit_body(
            &self,
            _: u64,
            _: &std::path::Path,
        ) -> Result<(), shprd_git::forge::ForgeError> {
            Ok(())
        }
        fn status(
            &self,
            n: u64,
        ) -> Result<shprd_git::forge::PrStatus, shprd_git::forge::ForgeError> {
            if self.1.get() {
                self.err()
            } else {
                self.0.status(n)
            }
        }
        fn merge(&self, _: u64, _: &str) -> Result<(), shprd_git::forge::ForgeError> {
            Ok(())
        }
        fn mergeable(&self, n: u64) -> Result<Option<bool>, shprd_git::forge::ForgeError> {
            if self.1.get() {
                self.err()
            } else {
                self.0.mergeable(n)
            }
        }
    }

    #[test]
    fn a_shown_card_survives_the_forge_failing_for_a_while() {
        let dir = tempfile::tempdir().expect("dir");
        let git = shprd_git::git::Git::new(dir.path());
        let run = |args: &[&str]| git.run(args).expect("git");
        let commit = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
        ];
        run(&["init", "-q", "-b", "main"]);
        run(&[&commit[..], &["a"]].concat());
        run(&["checkout", "-q", "-b", "integration/m12"]);
        run(&[&commit[..], &["b"]].concat());
        let forge = FlakyForge(
            MovingForge(std::cell::RefCell::new("aaa111".into()), true.into()),
            false.into(),
        );
        let release = release();
        let mut snap = snapshot(&run_with_a_task(), NOW);
        let shown = |snap: &mut crate::dto::SnapshotDto| {
            snap.integration_pr = Some(crate::dto::IntegrationPrDto {
                base: "main".into(),
                branch: "integration/m12".into(),
                landed: 1,
                url: None,
                head: None,
                summary: Default::default(),
            });
            crate::snapshot::settle_integration_pr(snap, dir.path(), &release, &forge);
            snap.integration_pr.as_ref().and_then(|p| p.head.clone())
        };
        assert_eq!(shown(&mut snap).as_deref(), Some("aaa111"));
        // The forge's GraphQL budget is spent: every question fails.
        forge.1.set(true);
        assert_eq!(
            shown(&mut snap).as_deref(),
            Some("aaa111"),
            "a forge that cannot answer does not take a shown card away"
        );
    }

    #[test]
    fn a_forge_that_cannot_answer_on_the_first_look_still_shows_the_card() {
        let dir = tempfile::tempdir().expect("dir");
        let git = shprd_git::git::Git::new(dir.path());
        let run = |args: &[&str]| git.run(args).expect("git");
        let commit = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
        ];
        run(&["init", "-q", "-b", "main"]);
        run(&[&commit[..], &["a"]].concat());
        run(&["checkout", "-q", "-b", "integration/m12"]);
        run(&[&commit[..], &["b"]].concat());
        // Down from the very first question: a restart under a spent rate limit.
        let forge = FlakyForge(
            MovingForge(std::cell::RefCell::new("aaa111".into()), true.into()),
            true.into(),
        );
        let release = release();
        let mut snap = snapshot(&run_with_a_task(), NOW);
        snap.integration_pr = Some(crate::dto::IntegrationPrDto {
            base: "main".into(),
            branch: "integration/m12".into(),
            landed: 1,
            url: None,
            head: None,
            summary: Default::default(),
        });
        crate::snapshot::settle_integration_pr(&mut snap, dir.path(), &release, &forge);
        assert!(
            snap.integration_pr.is_some(),
            "no forge answer yet is not a held card"
        );
        // The forge comes back, but the stand-in is kept for a short while:
        // a forge that is down is not asked again by every request.
        forge.1.set(false);
        crate::snapshot::settle_integration_pr(&mut snap, dir.path(), &release, &forge);
        let pr = snap.integration_pr.expect("still shown");
        assert_eq!(pr.head, None, "served from the short-lived stand-in");
    }

    #[test]
    fn the_card_targets_the_release_target_when_the_run_is_based_on_its_integration_branch() {
        let dir = tempfile::tempdir().expect("dir");
        let git = shprd_git::git::Git::new(dir.path());
        let commit = |m: &str| {
            ["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q"]
                .into_iter()
                .chain(["--allow-empty", "-m", m])
                .map(String::from)
                .collect::<Vec<_>>()
        };
        let run = |args: Vec<String>| {
            git.run(&args.iter().map(String::as_str).collect::<Vec<_>>())
                .expect("git")
        };
        run(vec!["init".into(), "-q".into(), "-b".into(), "main".into()]);
        run(commit("a"));
        run(["checkout", "-q", "-b", "integration/m12"]
            .map(String::from)
            .to_vec());
        run(commit("b"));
        let forge = MovingForge(std::cell::RefCell::new("aaa111".into()), true.into());
        let mut release = release();
        release.target = "main".into();
        // The run's base is its integration branch, as on purpose in a milestone.
        let mut state = run_with_a_task();
        if let Some(r) = state.run.as_mut() {
            r.base_branch = "integration/m12".into();
            r.integration_branch = "integration/m12".into();
        }
        let mut snap = snapshot(&state, NOW);
        snap.integration_pr = Some(crate::dto::IntegrationPrDto {
            base: "integration/m12".into(),
            branch: "integration/m12".into(),
            landed: 1,
            url: None,
            head: None,
            summary: Default::default(),
        });
        crate::snapshot::settle_integration_pr(&mut snap, dir.path(), &release, &forge);
        let pr = snap.integration_pr.expect("the release card shows");
        assert_eq!(pr.base, "main");
        assert_eq!(pr.branch, "integration/m12");
        assert_eq!(pr.url.as_deref(), Some("https://forge/pr/7"));
        assert_eq!(pr.head.as_deref(), Some("aaa111"));
    }

    #[test]
    fn a_cached_verdict_does_not_outlive_the_target_branch_moving() {
        let dir = tempfile::tempdir().expect("dir");
        let git = shprd_git::git::Git::new(dir.path());
        let commit = |m: &str| {
            ["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q"]
                .into_iter()
                .chain(["--allow-empty", "-m", m])
                .map(String::from)
                .collect::<Vec<_>>()
        };
        let run = |args: Vec<String>| {
            git.run(&args.iter().map(String::as_str).collect::<Vec<_>>())
                .expect("git")
        };
        run(vec!["init".into(), "-q".into(), "-b".into(), "main".into()]);
        run(commit("a"));
        run(["checkout", "-q", "-b", "integration/t"]
            .map(String::from)
            .to_vec());
        run(commit("b"));
        let forge = MovingForge(std::cell::RefCell::new("aaa111".into()), true.into());
        let release = release();
        let mut snap = snapshot(&run_with_a_task(), NOW);
        let shown = |snap: &mut crate::dto::SnapshotDto| {
            snap.integration_pr = Some(crate::dto::IntegrationPrDto {
                base: "main".into(),
                branch: "integration/t".into(),
                landed: 1,
                url: None,
                head: None,
                summary: Default::default(),
            });
            crate::snapshot::settle_integration_pr(snap, dir.path(), &release, &forge);
            snap.integration_pr.is_some()
        };
        assert!(shown(&mut snap), "clean and green shows the card");
        // The target moves and the pull request turns conflicting; its own
        // head is unchanged.
        run(["checkout", "-q", "main"].map(String::from).to_vec());
        run(commit("c"));
        forge.1.set(false);
        assert!(
            !shown(&mut snap),
            "a moved target is judged again, not served from the cache"
        );
    }

    #[test]
    fn the_integration_pr_leaves_once_merged_closed_or_empty() {
        use shprd_git::forge::PrLook;
        let dir = tempfile::tempdir().expect("dir");
        let git = shprd_git::git::Git::new(dir.path());
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "a",
            ],
            vec!["checkout", "-q", "-b", "integration/x"],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "b",
            ],
        ] {
            git.run(&args).expect("git");
        }
        let open = FakeForge(Some(PrLook {
            url: "https://forge/pr/1".into(),
            open: true,
        }));
        let closed = FakeForge(Some(PrLook {
            url: "https://forge/pr/1".into(),
            open: false,
        }));
        let none = FakeForge(None);
        let release = release();
        let judge =
            |f: &FakeForge| judge_integration_pr(dir.path(), "main", "integration/x", &release, f);
        assert_eq!(
            judge(&open),
            PrVerdict::Held,
            "a pull request that cannot be looked up is held, never shown unchecked"
        );
        assert_eq!(
            judge(&closed),
            PrVerdict::Gone,
            "merged or closed on the forge"
        );
        assert_eq!(
            judge(&none),
            PrVerdict::Held,
            "no forge word holds it: nothing proves clean and green"
        );
        // Once main has everything the branch has, there is nothing to merge.
        git.run(&["checkout", "-q", "main"]).expect("git");
        git.run(&["merge", "-q", "--ff-only", "integration/x"])
            .expect("git");
        assert_eq!(judge(&open), PrVerdict::Gone, "nothing left to merge");
    }

    #[test]
    fn the_integration_pr_waits_until_every_task_has_landed_or_dropped() {
        // A queued task is still to do: no pull request to show yet.
        assert_eq!(snapshot(&run_with_a_task(), NOW).integration_pr, None);
        // Landed: the card names where it merges and how many landed.
        let mut landed = run_with_a_task();
        landed.task_mut("T1").expect("T1").status = shprd_core::state::TaskStatus::Integrated;
        let pr = snapshot(&landed, NOW).integration_pr.expect("shown");
        assert_eq!(
            (pr.base.as_str(), pr.branch.as_str(), pr.landed),
            ("main", "integration/m9", 1)
        );
        // A run whose only task was dropped has nothing to merge.
        let dropped = with(vec![EventKind::TaskDropped {
            task: "T1".to_string(),
            reason: "no".to_string(),
        }]);
        assert_eq!(snapshot(&dropped, NOW).integration_pr, None);
        // A finished run keeps the card until the pull request is merged.
        landed.finished = true;
        assert!(snapshot(&landed, NOW).integration_pr.is_some());
    }

    #[test]
    fn a_ready_task_the_engine_lands_reads_landing_and_not_for_you() {
        let mut snap = snapshot(&run_with_a_task(), NOW);
        snap.tasks[0].derived.status = DerivedStatusDto::Ready;
        // A row the rules let land: a bare fixture has no review, so its Accept
        // reads as refused unless cleared here.
        snap.tasks[0].accept_blocked = None;
        let mut waits = LandWaits::default();
        // Waiting on the person (protected, or the policy asks): Ready, For you,
        // and it carries the Accept.
        waits.person.insert("T1".to_string());
        crate::snapshot::apply_landing(&mut snap, &waits);
        assert_eq!(snap.tasks[0].derived.status, DerivedStatusDto::Ready);
        assert!(snap.tasks[0].derived.for_you && snap.tasks[0].awaits_accept);
        let mut waits = LandWaits::default();
        waits.engine.insert("T1".to_string());
        snap.tasks[0].awaits_accept = false;
        crate::snapshot::apply_landing(&mut snap, &waits);
        assert!(!snap.tasks[0].awaits_accept);
        assert_eq!(snap.tasks[0].derived.status, DerivedStatusDto::Merging);
        assert_eq!(
            snap.tasks[0].derived.reason.as_deref(),
            Some(shprd_views::derived::LANDING)
        );
        assert!(!snap.tasks[0].derived.for_you);
    }

    #[test]
    fn queued_tasks_show_their_place_and_the_disk_wait_on_the_head() {
        let mut snap = snapshot(&run_with_a_task(), NOW);
        snap.tasks[0].derived.status = DerivedStatusDto::Ready;
        snap.tasks[0].accept_blocked = None;
        let mut waits = LandWaits::default();
        waits.engine.insert("T1".to_string());
        waits.queue = vec!["T0".into(), "T1".into(), "T2".into()];
        crate::snapshot::apply_landing(&mut snap, &waits);
        assert_eq!(
            snap.tasks[0].derived.reason.as_deref(),
            Some("Landing 2 of 3")
        );
        assert_eq!(
            (snap.tasks[0].landing_place, snap.tasks[0].landing_total),
            (Some(2), Some(3))
        );
        // The head waiting on the free-disk floor says so on its own row.
        let mut snap = snapshot(&run_with_a_task(), NOW);
        snap.tasks[0].derived.status = DerivedStatusDto::Ready;
        snap.tasks[0].accept_blocked = None;
        waits.queue = vec!["T1".into(), "T2".into()];
        waits.hold = Some((
            "T1".to_string(),
            "Waiting: the disk is too full".to_string(),
        ));
        crate::snapshot::apply_landing(&mut snap, &waits);
        assert_eq!(
            snap.tasks[0].derived.reason.as_deref(),
            Some("Waiting: the disk is too full")
        );
        assert_eq!(snap.tasks[0].landing_place, Some(1));
    }

    /// SHP-76: a Ready row whose Accept is withheld says why on the row itself.
    #[test]
    fn a_ready_row_with_accept_withheld_says_why_and_has_no_accept() {
        let held = |reason: &str| {
            let mut snap = snapshot(&run_with_a_task(), NOW);
            snap.tasks[0].derived.status = DerivedStatusDto::Ready;
            snap.tasks[0].derived.for_you = false;
            snap.tasks[0].awaits_accept = true;
            let mut waits = LandWaits::default();
            waits
                .held
                .insert(snap.tasks[0].id.clone(), reason.to_string());
            crate::snapshot::apply_landing(&mut snap, &waits);
            snap
        };
        let snap = held("its branch has commits after its review");
        assert_eq!(
            snap.tasks[0].derived.reason.as_deref(),
            Some("its branch has commits after its review")
        );
        assert!(snap.tasks[0].derived.for_you && !snap.tasks[0].awaits_accept);
        assert!(snap.tasks[0].accept_blocked.is_some());
        // The rules' own refusal (no hold) reads the same way.
        let mut snap = snapshot(&run_with_a_task(), NOW);
        snap.tasks[0].derived.status = DerivedStatusDto::Ready;
        snap.tasks[0].accept_blocked = Some("a gate failed".to_string());
        crate::snapshot::apply_landing(&mut snap, &LandWaits::default());
        assert_eq!(
            snap.tasks[0].derived.reason.as_deref(),
            Some("a gate failed")
        );
        assert!(!snap.tasks[0].awaits_accept);
    }

    #[test]
    fn a_held_branch_moved_card_has_a_counted_row_and_is_for_you() {
        use crate::dto::{CardKindDto, NeedDto, NeedsYouKindDto};
        for status in [DerivedStatusDto::NeedsYou, DerivedStatusDto::Ready] {
            let mut snap = snapshot(&run_with_a_task(), NOW);
            let id = snap.tasks[0].id.clone();
            snap.tasks[0].derived.status = status;
            snap.tasks[0].derived.for_you = false;
            snap.needs = vec![NeedDto {
                task: Some(id.clone()),
                body: shprd_core::tick::needs_you_body_moved(&id),
                default_action: String::new(),
                seq: 1,
                kind: CardKindDto::Decision,
                actions: vec![],
                key: "moved".into(),
                for_you: true,
            }];
            let mut waits = LandWaits::default();
            waits.held.insert(id.clone(), "moved".to_string());
            crate::snapshot::apply_landing(&mut snap, &waits);
            crate::snapshot::apply_needs_you(&mut snap);
            assert!(snap.tasks[0].derived.for_you, "{status:?}");
            assert!(snap.needs[0].for_you, "{status:?}");
            let list = snap.needs_you.expect("a list");
            assert_eq!(list.count, 1, "{status:?}");
            assert_eq!(list.items[0].kind, NeedsYouKindDto::Task);
        }
    }

    #[test]
    fn no_row_action_ever_reads_accept() {
        let mut snap = snapshot(&run_with_a_task(), NOW);
        let words = |snap: &mut crate::dto::SnapshotDto| {
            crate::snapshot::apply_row_action(snap);
            snap.tasks[0].row_action
        };
        snap.tasks[0].derived.status = DerivedStatusDto::Ready;
        snap.tasks[0].accept_blocked = None;
        snap.tasks[0].derived.for_you = false;
        assert_eq!(words(&mut snap), crate::dto::RowActionDto::Review);
        // Neither a flag, a for-you row nor a needs-you row makes it an Accept:
        // the run's pull request is the person's one gate.
        snap.tasks[0].awaits_accept = true;
        snap.tasks[0].derived.for_you = true;
        assert_eq!(words(&mut snap), crate::dto::RowActionDto::Review);
        snap.tasks[0].derived.status = DerivedStatusDto::NeedsYou;
        assert_eq!(words(&mut snap), crate::dto::RowActionDto::Review);
        snap.tasks[0].derived.status = DerivedStatusDto::Working;
        assert_eq!(words(&mut snap), crate::dto::RowActionDto::Review);
    }

    /// SHP-82: a blocked Ready row names the button that works, never Accept.
    #[test]
    fn a_blocked_ready_row_reads_reopen_or_override_never_accept() {
        let mut snap = snapshot(&run_with_a_task(), NOW);
        snap.tasks[0].derived.status = DerivedStatusDto::Ready;
        snap.tasks[0].accept_blocked = Some("a gate failed".to_string());
        // The same path the API runs: landing marks it for you, then row_action.
        crate::snapshot::apply_landing(&mut snap, &LandWaits::default());
        crate::snapshot::apply_row_action(&mut snap);
        assert_eq!(snap.tasks[0].row_action, crate::dto::RowActionDto::Reopen);
        snap.tasks[0].override_releases = true;
        crate::snapshot::apply_row_action(&mut snap);
        assert_eq!(snap.tasks[0].row_action, crate::dto::RowActionDto::Override);
    }

    #[test]
    fn for_you_is_true_only_for_what_is_the_persons() {
        use shprd_core::event::EventKind as K;
        let spawned = |task: &str| K::Spawned {
            task: task.to_string(),
            attempt: 1,
            agent: "claude".to_string(),
            model: None,
            worktree: "/wt".to_string(),
            branch: "b".to_string(),
        };
        let mut state = with(vec![spawned("T1")]);
        let snap = snapshot(&state, NOW);
        // Working: not the person's.
        assert!(
            !snap.tasks[0].derived.for_you,
            "{:?}",
            snap.tasks[0].derived
        );
        // An operational card: not the person's (an agent's ask is, see the views test).
        std::sync::Arc::make_mut(&mut state.escalations).push(shprd_core::state::Escalation {
            seq: 90,
            task: Some("T1".to_string()),
            body: "review brief not delivered".to_string(),
            default_action: "ask".to_string(),
            by_agent: false,
            at_ms: 0,
        });
        assert!(!snapshot(&state, NOW).tasks[0].derived.for_you);
    }

    #[test]
    fn a_snapshot_with_one_of_each_marks_only_the_persons_for_you() {
        use shprd_core::event::EventKind as K;
        use shprd_core::state::TaskStatus as S;
        let added = |id: &str| K::TaskAdded {
            task: id.to_string(),
            title: format!("task {id}"),
            scope: Vec::new(),
            acceptance: vec!["it works".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        };
        let mut state = with(vec![
            added("T2"),
            added("T3"),
            added("T4"),
            added("T5"),
            added("T6"),
            added("T7"),
        ]);
        // T1 queued, T2 working, T3 done, T4 dropped, T5 ready (Accept), T6 landing,
        // T7 ready with a worker's question open.
        for (id, status) in [
            ("T2", S::Working),
            ("T3", S::Integrated),
            ("T4", S::Dropped),
            ("T5", S::Passed),
            ("T6", S::Passed),
            ("T7", S::Working),
        ] {
            state.task_mut(id).expect(id).status = status;
        }
        let mut ask = record("ask-1", None, None);
        ask.task = "T7".to_string();
        std::sync::Arc::make_mut(&mut state.asks)
            .insert(("T7".to_string(), "ask-1".to_string()), ask);
        let mut snap = snapshot(&state, NOW);
        // T5 and T6 are land-ready: bare fixtures have no review, so clear the
        // refusal the rules would otherwise read on them.
        for task in &mut snap.tasks {
            if matches!(task.id.as_str(), "T5" | "T6") {
                task.accept_blocked = None;
            }
        }
        let mut landing = LandWaits::default();
        landing.engine.insert("T6".to_string());
        landing.person.insert("T5".to_string());
        crate::snapshot::apply_landing(&mut snap, &landing);
        let for_you: Vec<(&str, bool)> = snap
            .tasks
            .iter()
            .map(|t| (t.id.as_str(), t.derived.for_you))
            .collect();
        assert_eq!(
            for_you,
            vec![
                ("T1", false), // queued
                ("T2", false), // working
                ("T3", false), // done
                ("T4", false), // dropped
                ("T5", true),  // ready, waits for Accept
                ("T6", false), // landing by itself
                ("T7", true),  // a worker's question
            ],
            "{:?}",
            snap.tasks.iter().map(|t| &t.derived).collect::<Vec<_>>()
        );
        // The release / integration PR card is the person's too: it shows once
        // every task has landed or been dropped.
        for id in ["T1", "T2", "T5", "T6", "T7"] {
            state.task_mut(id).expect(id).status = S::Integrated;
        }
        assert!(snapshot(&state, NOW).integration_pr.is_some());
    }

    #[test]
    fn an_operational_card_is_visible_but_not_for_you() {
        use shprd_core::event::EventKind as K;
        let mut state = with(vec![K::Spawned {
            task: "T1".to_string(),
            attempt: 1,
            agent: "claude".to_string(),
            model: None,
            worktree: "/wt".to_string(),
            branch: "b".to_string(),
        }]);
        std::sync::Arc::make_mut(&mut state.escalations).push(shprd_core::state::Escalation {
            seq: 90,
            task: Some("T1".to_string()),
            body: "review brief not delivered".to_string(),
            default_action: "ask".to_string(),
            by_agent: false,
            at_ms: 0,
        });
        let task = snapshot(&state, NOW).tasks.remove(0);
        assert_eq!(task.derived.status, DerivedStatusDto::NeedsYou);
        assert!(!task.derived.for_you, "{:?}", task.derived);
    }

    #[test]
    fn a_run_wide_engine_card_is_not_for_you_and_an_agents_is() {
        let mut state = with(vec![]);
        let escalation = |seq, by_agent| shprd_core::state::Escalation {
            seq,
            task: None,
            body: "The local `main` has commits the remote lacks: abc fix".to_string(),
            default_action: "push".to_string(),
            by_agent,
            at_ms: 0,
        };
        std::sync::Arc::make_mut(&mut state.escalations).push(escalation(90, false));
        std::sync::Arc::make_mut(&mut state.escalations).push(escalation(91, true));
        let needs = snapshot(&state, NOW).needs;
        let for_you = |seq| {
            needs
                .iter()
                .find(|need| need.seq == seq)
                .map(|need| need.for_you)
        };
        assert_eq!(for_you(90), Some(false));
        assert_eq!(for_you(91), Some(true));
        // Dismissed: the card is history and is drawn nowhere.
        state.dismissed_needs.insert(90);
        assert!(
            snapshot(&state, NOW)
                .needs
                .iter()
                .all(|need| need.seq != 90)
        );
    }
}
