//! The release pull request's gate in the tick: conflicts are synced or told,
//! failing checks are told by name, and neither raises a card.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use shprd_core::event::{Actor, EventKind};
use shprd_core::log::{Clock, EventLog, SystemClock};
use shprd_core::state::RunState;
use shprd_core::tick::PrFacts;
use shprd_git::forge::{Forge, ForgeError, Pr, PrStatus};
use shprd_server::hub::Hub;
use shprd_server::tick::FactsSource;
use shprd_server::{Coordinator, NewsDesk, Worker};
use tempfile::TempDir;

/// A forge with one open release pull request whose state a test scripts.
struct Scripted {
    conflicts: bool,
    checks: Option<bool>,
    failing: Vec<String>,
}

impl Forge for Scripted {
    fn find_open(&self, head: &str) -> Result<Option<Pr>, ForgeError> {
        Ok(Some(Pr {
            number: 9,
            url: "https://forge/pr/9".into(),
            head: head.into(),
        }))
    }
    // The run's own pull request is opened by the engine's integration pass,
    // not by the release gate this file tests; both stay quiet here.
    fn create(&self, _: &str, head: &str, _: &str, _: &Path) -> Result<Pr, ForgeError> {
        Ok(Pr {
            number: 9,
            url: "https://forge/pr/9".into(),
            head: head.into(),
        })
    }
    fn edit_body(&self, _: u64, _: &Path) -> Result<(), ForgeError> {
        Ok(())
    }
    fn status(&self, _: u64) -> Result<PrStatus, ForgeError> {
        Ok(PrStatus {
            approved: false,
            checks_passed: self.checks,
            merged: false,
            head_sha: "abc".into(),
            checks_detail: Default::default(),
        })
    }
    fn merge(&self, _: u64, _: &str) -> Result<(), ForgeError> {
        panic!("the gate never merges")
    }
    fn mergeable(&self, _: u64) -> Result<Option<bool>, ForgeError> {
        Ok(Some(!self.conflicts))
    }
    fn failing_checks(&self, _: u64) -> Result<Vec<String>, ForgeError> {
        Ok(self.failing.clone())
    }
}

#[derive(Default)]
struct Host {
    told: Mutex<Vec<String>>,
}

impl Coordinator for Host {
    fn pane(&self, _: &RunState) -> Option<String> {
        Some("pane-1".into())
    }
    fn tell(&self, _: &str, text: &str) -> Result<(), String> {
        self.told.lock().unwrap().push(text.to_owned());
        Ok(())
    }
}

struct Facts;

impl FactsSource for Facts {
    fn pr(&self, _: &shprd_core::state::Task, _: &RunState) -> Option<PrFacts> {
        None
    }
    fn live(&self, _: &RunState) -> BTreeSet<String> {
        BTreeSet::new()
    }
}

struct World {
    _temp: TempDir,
    repo: PathBuf,
    home: PathBuf,
    origin: PathBuf,
    host: Arc<Host>,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

impl World {
    /// A repository with a remote, `main`, and an `integration/m9` one commit
    /// ahead, with every task landed; `settings` is the person's settings file.
    fn new(settings: &str) -> World {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("shprd");
        let home = temp.path().join("home");
        let origin = temp.path().join("origin.git");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        git(
            temp.path(),
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(&repo, &["init", "-q", "-b", "main"]);
        // The sync commits a merge from inside the repository, so it needs an
        // identity of its own; CI machines have no global one.
        git(&repo, &["config", "user.name", "shprd test"]);
        git(&repo, &["config", "user.email", "test@shprd.invalid"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        std::fs::write(repo.join(".gitignore"), ".shprd/\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "a"]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["checkout", "-q", "-b", "integration/m9"]);
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "b"]);
        git(&repo, &["push", "-q", "origin", "integration/m9"]);
        // The base moves on after the release branch was cut.
        git(&repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("c.txt"), "c\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "c"]);
        git(&repo, &["push", "-q", "origin", "main"]);
        let dir = home.join(".config").join("shprd");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.toml"), settings).unwrap();
        let world = World {
            _temp: temp,
            repo,
            home,
            origin,
            host: Arc::new(Host::default()),
        };
        world.append(EventKind::RunStarted {
            run_id: "r1".into(),
            repo: world.repo.display().to_string(),
            base_branch: "main".into(),
            integration_branch: "integration/m9".into(),
        });
        world.append(EventKind::TaskAdded {
            task: "T1".into(),
            title: "one".into(),
            scope: vec!["b.txt".into()],
            acceptance: vec!["ok".into()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        });
        world.append(EventKind::Spawned {
            task: "T1".into(),
            attempt: 1,
            agent: "claude".into(),
            model: None,
            worktree: "/wt/T1".into(),
            branch: "shprd/r1/T1".into(),
        });
        world.append(EventKind::Reported {
            task: "T1".into(),
            attempt: 1,
            status: shprd_core::event::ReportStatus::Completed,
            summary: "done".into(),
            tests: Vec::new(),
            checks: vec![shprd_core::event::CheckReport {
                gate: "tests".into(),
                command: "cargo test".into(),
                exit_code: Some(0),
                output_tail: String::new(),
                pre_existing: None,
            }],
            changed_paths: Vec::new(),
            commit: Some("abc".into()),
            skills_used: Vec::new(),
            proofs: Vec::new(),
        });
        world.append(EventKind::ReviewRequested {
            task: "T1".into(),
            attempt: 1,
            reviewer: "codex".into(),
            degraded: false,
            note: None,
            head: None,
        });
        world.append(EventKind::GatePassed {
            task: "T1".into(),
            attempt: 1,
            gate: "review".into(),
            findings: Vec::new(),
            source: Some(shprd_core::event::ReviewSource {
                reviewer: "codex".into(),
                findings_sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                    .into(),
                request_seq: 6,
            }),
        });
        world.append(EventKind::Integrated {
            task: "T1".into(),
            commits: vec!["abc".into()],
        });
        world
    }

    fn append(&self, kind: EventKind) {
        let path = self.repo.join(".shprd").join("events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut log = EventLog::open(&path).unwrap();
        log.append(Actor::Engine, kind, &SystemClock).unwrap();
    }

    fn pass(&self, forge: Scripted) {
        let start: shprd_server::Starter = Arc::new(|_: &Path, t: &str| Ok(format!("started {t}")));
        let worker = Worker {
            repo: self.repo.clone(),
            home: self.home.clone(),
            state_dir: shprd_server::state_dir(&shprd_server::state_home(&self.home, None)),
            config: shprd_core::config::Config::default(),
            facts: Arc::new(Facts),
            fallback: None,
            forge: Arc::new(forge),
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
            news: Some(NewsDesk {
                coordinator: self.host.clone(),
                settle_ms: 0,
                clock: Arc::new(SystemClock) as Arc<dyn Clock + Send + Sync>,
            }),
            free_space: None,
            history: None,
        };
        worker.tick().expect("the pass ran");
    }

    fn told(&self) -> Vec<String> {
        self.host.told.lock().unwrap().clone()
    }

    fn state(&self) -> RunState {
        let path = self.repo.join(".shprd").join("events.jsonl");
        RunState::fold(&EventLog::read_all(&path).unwrap().events).unwrap()
    }

    fn remote_has(&self, branch: &str, file: &str) -> bool {
        Command::new("git")
            .args(["cat-file", "-e", &format!("{branch}:{file}")])
            .current_dir(&self.origin)
            .status()
            .unwrap()
            .success()
    }
}

fn red(jobs: &[&str]) -> Scripted {
    Scripted {
        conflicts: false,
        checks: Some(false),
        failing: jobs.iter().map(|s| s.to_string()).collect(),
    }
}

fn conflicting() -> Scripted {
    Scripted {
        conflicts: true,
        checks: Some(true),
        failing: Vec::new(),
    }
}

#[test]
fn failing_checks_tell_the_coordinator_the_jobs_once_and_raise_no_card() {
    for settings in [
        "version = 1\n",
        "version = 1\n\n[tasks]\nrelease_sync = \"none\"\n",
    ] {
        let world = World::new(settings);
        world.pass(red(&["lint", "web"]));
        world.pass(red(&["lint", "web"]));
        let told = world.told();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("lint, web"), "{told:?}");
        assert!(world.state().escalations.is_empty(), "no escalation card");
    }
}

#[test]
fn green_and_clean_says_nothing() {
    let world = World::new("version = 1\n");
    world.pass(Scripted {
        conflicts: false,
        checks: Some(true),
        failing: Vec::new(),
    });
    assert!(world.told().is_empty());
}

#[test]
fn a_conflict_with_sync_none_is_told_and_nothing_moves() {
    let world = World::new("version = 1\n\n[tasks]\nrelease_sync = \"none\"\n");
    world.pass(conflicting());
    let told = world.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("conflicts with main"), "{told:?}");
    assert!(!world.remote_has("integration/m9", "c.txt"), "no sync ran");
    assert!(world.state().escalations.is_empty());
}

#[test]
fn a_conflict_with_sync_merge_merges_the_target_in_and_pushes_the_release_branch() {
    let world = World::new("version = 1\n");
    world.pass(conflicting());
    assert!(world.told().is_empty(), "synced, so nothing to tell");
    assert!(
        world.remote_has("integration/m9", "c.txt"),
        "the target was merged in"
    );
    assert!(world.remote_has("integration/m9", "b.txt"));
    // The target branch is only read, never pushed.
    assert_eq!(
        git(&world.origin, &["rev-list", "--count", "main"]),
        "2",
        "main still has its own two commits"
    );
    let path = world.repo.join(".shprd").join("events.jsonl");
    let events = EventLog::read_all(&path).unwrap().events;
    assert!(
        events
            .iter()
            .any(|event| matches!(event.kind, EventKind::BaseSynced { .. })),
        "the sync is recorded"
    );
}
