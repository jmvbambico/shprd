//! The disk floor: below `tasks.min_free_gb` the tick cleans first, holds new
//! workers if that is not enough, raises one card for the coordinator, and
//! starts again by itself once space is back. A fake reader stands in for `df`.
//! The same pass harness also covers the desktop layout card (SHP-250).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use shprd_core::event::{Actor, Event, EventKind};
use shprd_core::log::{EventLog, SystemClock};
use shprd_core::state::{RunState, Task};
use shprd_core::tick::PrFacts;
use shprd_git::forge::{Forge, ForgeError, Pr, PrStatus};
use shprd_server::Worker;
use shprd_server::disk::{FreeSpace, GIB};
use shprd_server::hub::Hub;
use shprd_server::tick::{FactsSource, SharedForge};
use tempfile::TempDir;

#[derive(Debug)]
struct NoForge;

impl Forge for NoForge {
    fn find_open(&self, _head: &str) -> Result<Option<Pr>, ForgeError> {
        Ok(None)
    }
    fn create(&self, _: &str, _: &str, _: &str, _: &Path) -> Result<Pr, ForgeError> {
        Err(ForgeError::Failed {
            args: vec![],
            code: Some(1),
            stderr: String::new(),
        })
    }
    fn edit_body(&self, _: u64, _: &Path) -> Result<(), ForgeError> {
        Ok(())
    }
    fn status(&self, _: u64) -> Result<PrStatus, ForgeError> {
        Err(ForgeError::Failed {
            args: vec![],
            code: Some(1),
            stderr: String::new(),
        })
    }
    fn merge(&self, _: u64, _: &str) -> Result<(), ForgeError> {
        Err(ForgeError::Failed {
            args: vec![],
            code: Some(1),
            stderr: String::new(),
        })
    }
}

struct NoFacts;

impl FactsSource for NoFacts {
    fn pr(&self, _task: &Task, _state: &RunState) -> Option<PrFacts> {
        None
    }
    fn live(&self, _state: &RunState) -> BTreeSet<String> {
        BTreeSet::new()
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t.invalid"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A real repository with run `r1` and task A queued.
struct Fixture {
    _temp: TempDir,
    repo: PathBuf,
    home: PathBuf,
    /// Free bytes the fake reader reports.
    free: Arc<AtomicU64>,
    /// Tasks the starter was asked to start.
    started: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn new() -> Fixture {
        let temp = TempDir::new().expect("temp dir");
        let base = temp.path().canonicalize().expect("canonical temp");
        let repo = base.join("repo");
        let home = base.join("home");
        std::fs::create_dir_all(repo.join(".shprd")).expect("mkdir");
        std::fs::create_dir_all(&home).expect("mkdir home");
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a").expect("write");
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let mut log = EventLog::open(&repo.join(".shprd").join("events.jsonl")).expect("log");
        let clock = SystemClock;
        for kind in [
            EventKind::RunStarted {
                run_id: String::from("r1"),
                repo: repo.display().to_string(),
                base_branch: String::from("main"),
                integration_branch: String::from("integration/m8"),
            },
            EventKind::TaskAdded {
                task: String::from("A"),
                title: String::from("task A"),
                scope: vec![String::from("a.txt")],
                acceptance: vec![String::from("it works")],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
        ] {
            log.append(Actor::Engine, kind, &clock).expect("append");
        }
        Fixture {
            _temp: temp,
            repo,
            home,
            free: Arc::new(AtomicU64::new(100 * GIB)),
            started: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// A worker whose free space is `reader`.
    fn worker(&self, reader: FreeSpace) -> Worker {
        let started = Arc::clone(&self.started);
        let start: shprd_server::Starter = Arc::new(move |_repo: &Path, task: &str| {
            started.lock().unwrap().push(task.to_string());
            Ok(format!("started {task}"))
        });
        let forge: SharedForge = Arc::new(NoForge);
        Worker {
            repo: self.repo.clone(),
            home: self.home.clone(),
            state_dir: shprd_server::state_dir(&shprd_server::state_home(&self.home, None)),
            config: shprd_core::config::Config::default(),
            facts: Arc::new(NoFacts),
            fallback: None,
            forge,
            local: false,
            start,
            fix_clash: None,
            review: None,
            close_reviewer: None,
            switch_reviewers: None,
            probe_stuck: None,
            close_worker: None,
            sweep_asks: None,
            actor: Actor::Engine,
            after_write: None,
            hub: Hub::new(),
            news: None,
            free_space: Some(reader),
            history: None,
        }
    }

    /// A reader of `self.free`.
    fn plain(&self) -> FreeSpace {
        let free = Arc::clone(&self.free);
        Arc::new(move |_| Some(free.load(Ordering::SeqCst)))
    }

    fn events(&self) -> Vec<Event> {
        EventLog::read_all(&self.repo.join(".shprd").join("events.jsonl"))
            .expect("read the log")
            .events
    }

    /// The run-wide cards the log holds.
    fn cards(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|event| match event.kind {
                EventKind::Escalated {
                    task: None, body, ..
                } => Some(body),
                _ => None,
            })
            .collect()
    }

    fn started(&self) -> Vec<String> {
        self.started.lock().unwrap().clone()
    }
}

#[test]
fn a_start_is_allowed_above_the_floor() {
    let fixture = Fixture::new();
    let worker = fixture.worker(fixture.plain());
    worker.tick().expect("the pass ran");
    assert_eq!(fixture.started(), vec!["A".to_string()]);
    assert!(fixture.cards().is_empty());
}

#[test]
fn cleanup_runs_first_and_the_start_follows_when_it_frees_enough() {
    let fixture = Fixture::new();
    // A past run's worktree under the worktree root: the janitor removes it.
    let past = fixture.home.join(".shprd/wt/repo/old-run/T");
    git(
        &fixture.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "old",
            &past.display().to_string(),
        ],
    );
    let probe = past.clone();
    let reader: FreeSpace = Arc::new(move |_| Some(if probe.exists() { GIB } else { 100 * GIB }));
    let worker = fixture.worker(reader);
    worker.tick().expect("the pass ran");
    assert!(
        !past.exists(),
        "the janitor removed the past run's worktree"
    );
    assert_eq!(fixture.started(), vec!["A".to_string()]);
    assert!(fixture.cards().is_empty());
}

#[test]
fn below_the_floor_nothing_starts_and_one_card_is_raised_across_passes() {
    let fixture = Fixture::new();
    fixture.free.store(GIB, Ordering::SeqCst);
    let worker = fixture.worker(fixture.plain());
    for _ in 0..3 {
        worker.tick().expect("the pass ran");
    }
    assert!(fixture.started().is_empty(), "no worker started");
    let cards = fixture.cards();
    assert_eq!(cards.len(), 1, "one card, not one per pass: {cards:?}");
    assert!(cards[0].contains("1.0 GB"), "{}", cards[0]);
    assert!(cards[0].contains("15 GB"), "{}", cards[0]);
}

#[test]
fn starts_resume_by_themselves_once_space_is_back() {
    let fixture = Fixture::new();
    fixture.free.store(GIB, Ordering::SeqCst);
    let worker = fixture.worker(fixture.plain());
    worker.tick().expect("the pass ran");
    assert!(fixture.started().is_empty());
    fixture.free.store(50 * GIB, Ordering::SeqCst);
    worker.tick().expect("the pass ran");
    assert_eq!(fixture.started(), vec!["A".to_string()]);
    assert_eq!(fixture.cards().len(), 1, "resuming raises nothing");
}

#[test]
fn a_cleared_disk_card_is_closed_even_when_nothing_waits_to_start() {
    let fixture = Fixture::new();
    fixture.free.store(GIB, Ordering::SeqCst);
    let worker = fixture.worker(fixture.plain());
    worker.tick().expect("the pass ran");
    let dismissed = |fixture: &Fixture| {
        fixture
            .events()
            .iter()
            .filter(|event| matches!(event.kind, EventKind::NeedDismissed { .. }))
            .count()
    };
    assert_eq!(
        dismissed(&fixture),
        0,
        "the card is open while the disk is low"
    );
    // Space is back and the task was handed in: no start is attempted, and the
    // card must still close.
    fixture.free.store(70 * GIB, Ordering::SeqCst);
    worker.tick().expect("the pass ran");
    assert_eq!(dismissed(&fixture), 1, "the cleared card is closed");
    worker.tick().expect("the pass ran");
    assert_eq!(dismissed(&fixture), 1, "and closed once");
}

/// Both sides of the floor with an injected reading (never the host's disk):
/// a floor of 10 GB holds the start at 9 GB free and lets it through at 11 GB.
#[test]
fn the_floor_holds_starts_just_below_it_and_lets_them_through_just_above() {
    let fixture = Fixture::new();
    let dir = fixture.home.join(".config").join("shprd");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("settings.toml"), "[tasks]\nmin_free_gb = 10\n").expect("write");
    fixture.free.store(9 * GIB, Ordering::SeqCst);
    let worker = fixture.worker(fixture.plain());
    worker.tick().expect("the pass ran");
    assert!(fixture.started().is_empty(), "held below the floor");
    assert_eq!(fixture.cards().len(), 1, "one card says why");
    fixture.free.store(11 * GIB, Ordering::SeqCst);
    worker.tick().expect("the pass ran");
    assert_eq!(fixture.started(), vec!["A".to_string()]);
}

#[test]
fn a_floor_of_zero_never_holds() {
    let fixture = Fixture::new();
    let dir = fixture.home.join(".config").join("shprd");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("settings.toml"), "[tasks]\nmin_free_gb = 0\n").expect("write");
    fixture.free.store(GIB, Ordering::SeqCst);
    let worker = fixture.worker(fixture.plain());
    worker.tick().expect("the pass ran");
    assert_eq!(fixture.started(), vec!["A".to_string()]);
}

#[test]
fn df_output_parses_to_the_available_bytes() {
    let text = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/disk3s5 971350180 700000000 4800000 99% /\n";
    assert_eq!(shprd_server::disk::parse_df(text), Some(4_800_000 * 1024));
    assert_eq!(shprd_server::disk::parse_df(""), None);
}

/// A layout upgrade that met a clash is one run-wide card naming it and the
/// command, raised once however many passes run, and closed when the clash is
/// gone.
#[test]
fn a_layout_clash_is_one_card_naming_the_command_and_closes_when_settled() {
    use shprd_server::layout_update::{CARD_PREFIX, LayoutUpdate};
    let fixture = Fixture::new();
    let worker = fixture.worker(fixture.plain());
    let record = LayoutUpdate {
        updated_to: None,
        clashes: vec![String::from("layouts/shprd.json was edited")],
    };
    record.write(&worker.state_dir).unwrap();
    worker.tick().expect("the pass ran");
    worker.tick().expect("the pass ran");
    let cards: Vec<String> = fixture
        .cards()
        .into_iter()
        .filter(|body| body.starts_with(CARD_PREFIX))
        .collect();
    assert_eq!(cards.len(), 1, "raised once across passes");
    assert!(cards[0].contains("layouts/shprd.json was edited"));
    assert!(cards[0].contains("shprd install herdr-desktop"));
    let dismissed = |fixture: &Fixture| {
        fixture
            .events()
            .iter()
            .filter(|event| matches!(event.kind, EventKind::NeedDismissed { .. }))
            .count()
    };
    assert_eq!(dismissed(&fixture), 0);
    LayoutUpdate::default().write(&worker.state_dir).unwrap();
    worker.tick().expect("the pass ran");
    assert_eq!(dismissed(&fixture), 1, "the settled clash closes its card");
}

#[test]
fn a_full_disk_in_a_command_output_is_told_apart_and_waiting_for_space_polls() {
    use std::cell::Cell;
    assert!(shprd_server::disk::is_no_space(
        "error: No space left on device (os error 28)"
    ));
    assert!(!shprd_server::disk::is_no_space("assertion failed"));
    let polls = Cell::new(0u32);
    let reader: FreeSpace = Arc::new(|_| Some(GIB));
    let waited = shprd_server::disk::wait_for_space(
        &reader,
        Path::new("/tmp"),
        15,
        std::time::Duration::from_secs(60),
        std::time::Duration::from_secs(15),
        &|_| polls.set(polls.get() + 1),
    );
    assert!(!waited, "space never came back");
    assert_eq!(polls.get(), 4);
    let back: FreeSpace = Arc::new(|_| Some(20 * GIB));
    assert!(shprd_server::disk::wait_for_space(
        &back,
        Path::new("/tmp"),
        15,
        std::time::Duration::from_secs(60),
        std::time::Duration::from_secs(15),
        &|_| {},
    ));
}

/// The environment the engine gives the up-to-date check's commands (and the
/// integration gate) turns incremental builds off, as a worker's own is.
#[test]
fn the_up_to_date_checks_environment_turns_cargo_incremental_off() {
    let fixture = Fixture::new();
    let dir = fixture.home.join(".config").join("shprd");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(
        dir.join("settings.toml"),
        "[tasks]\nbuild_cache = \"CARGO_TARGET_DIR\"\n",
    )
    .expect("write");
    let worker = fixture.worker(fixture.plain());
    let pairs = worker.build_cache_env("r1", &fixture.repo, "A");
    assert!(
        pairs.contains(&("CARGO_INCREMENTAL".to_string(), Some("0".to_string()))),
        "{pairs:?}"
    );
    assert!(
        pairs.iter().any(|(name, _)| name == "CARGO_TARGET_DIR"),
        "{pairs:?}"
    );
}
