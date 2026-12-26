//! The run's one pull request, opened by the engine once every task has landed:
//! the full checks run on the integration branch first, the pull request opens
//! once and only once, and a red gate goes to the coordinator, not the person.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use shprd_core::config::{Config, Gates, Land, MergePolicy};
use shprd_core::event::{Actor, EventKind};
use shprd_core::log::{Clock, EventLog, SystemClock};
use shprd_core::state::RunState;
use shprd_core::tick::PrFacts;
use shprd_git::forge::{Forge, ForgeError, Pr, PrStatus};
use shprd_server::hub::Hub;
use shprd_server::tick::FactsSource;
use shprd_server::{Coordinator, NewsDesk, Worker};
use tempfile::TempDir;

/// A forge that records the pull requests the engine opens.
#[derive(Default)]
struct Recorder {
    /// `(base, head, title, body)` of every pull request created.
    created: Mutex<Vec<(String, String, String, String)>>,
    /// How many times a body was refreshed.
    edited: Mutex<u32>,
}

impl Forge for Recorder {
    fn find_open(&self, head: &str) -> Result<Option<Pr>, ForgeError> {
        let created = self.created.lock().unwrap();
        Ok(created.iter().position(|pr| pr.1 == head).map(|n| Pr {
            number: n as u64 + 1,
            url: format!("https://forge/pr/{}", n + 1),
            head: head.into(),
        }))
    }
    fn create(&self, base: &str, head: &str, title: &str, body: &Path) -> Result<Pr, ForgeError> {
        let mut created = self.created.lock().unwrap();
        created.push((
            base.into(),
            head.into(),
            title.into(),
            std::fs::read_to_string(body).unwrap(),
        ));
        Ok(Pr {
            number: created.len() as u64,
            url: format!("https://forge/pr/{}", created.len()),
            head: head.into(),
        })
    }
    fn edit_body(&self, _: u64, _: &Path) -> Result<(), ForgeError> {
        *self.edited.lock().unwrap() += 1;
        Ok(())
    }
    fn status(&self, _: u64) -> Result<PrStatus, ForgeError> {
        Ok(PrStatus {
            approved: false,
            checks_passed: Some(true),
            merged: false,
            head_sha: "abc".into(),
            checks_detail: Default::default(),
        })
    }
    fn merge(&self, _: u64, _: &str) -> Result<(), ForgeError> {
        panic!("the engine never merges the release pull request")
    }
    fn mergeable(&self, _: u64) -> Result<Option<bool>, ForgeError> {
        Ok(Some(true))
    }
    fn failing_checks(&self, _: u64) -> Result<Vec<String>, ForgeError> {
        Ok(Vec::new())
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
    forge: Arc<Recorder>,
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
            forge: Arc::new(Recorder::default()),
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

    fn pass(&self, config: Config) {
        let start: shprd_server::Starter = Arc::new(|_: &Path, t: &str| Ok(format!("started {t}")));
        let worker = Worker {
            repo: self.repo.clone(),
            home: self.home.clone(),
            state_dir: shprd_server::state_dir(&shprd_server::state_home(&self.home, None)),
            config,
            facts: Arc::new(Facts),
            fallback: None,
            forge: self.forge.clone(),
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

/// A config whose merge policy is `merge` and whose full checks are `gate`.
fn config(merge: MergePolicy, gate: &[&str]) -> Config {
    Config {
        land: Land {
            merge,
            protected: Vec::new(),
        },
        gates: Gates {
            integration: gate.iter().map(|c| c.to_string()).collect(),
            ..Gates::default()
        },
        ..Config::default()
    }
}

fn full_gates(world: &World) -> Vec<(bool, String)> {
    let path = world.repo.join(".shprd").join("events.jsonl");
    EventLog::read_all(&path)
        .unwrap()
        .events
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::FullGate { passed, steps, .. } => Some((
                passed,
                steps
                    .iter()
                    .map(|s| s.output_tail.clone())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn a_green_full_gate_opens_one_pull_request_into_the_release_target() {
    let world = World::new("version = 1\n");
    for _ in 0..3 {
        world.pass(config(MergePolicy::Auto, &["true"]));
    }
    let created = world.forge.created.lock().unwrap().clone();
    assert_eq!(created.len(), 1, "opened once and only once: {created:?}");
    assert_eq!(
        (created[0].0.as_str(), created[0].1.as_str()),
        ("main", "integration/m9")
    );
    let body = &created[0].3;
    assert!(
        body.contains("- T1: done (one)"),
        "the task and its summary: {body}"
    );
    assert!(
        body.contains("Review: passed by codex"),
        "its review outcome: {body}"
    );
    assert_eq!(full_gates(&world).len(), 1, "the gate ran once");
    assert!(full_gates(&world)[0].0);
    assert!(
        world.remote_has("integration/m9", "b.txt"),
        "the branch was pushed"
    );
    let state = world.state();
    assert!(state.pr.is_some(), "the pull request is in the log");
    assert!(world.told().is_empty(), "nobody is told on a green run");
}

#[test]
fn a_merged_pull_request_is_not_opened_again() {
    let world = World::new("version = 1\n");
    world.pass(config(MergePolicy::Auto, &["true"]));
    world.append(EventKind::PrMerged {
        number: 1,
        head: "abc".into(),
    });
    // The forge no longer lists it open, as after a real merge.
    world.forge.created.lock().unwrap().clear();
    world.forge.created.lock().unwrap().push((
        String::new(),
        "gone".into(),
        String::new(),
        String::new(),
    ));
    world.pass(config(MergePolicy::Auto, &["true"]));
    assert_eq!(
        world.forge.created.lock().unwrap().len(),
        1,
        "no second pull request"
    );
}

#[test]
fn a_failing_full_gate_tells_the_coordinator_once_and_opens_nothing() {
    let world = World::new("version = 1\n");
    let red = config(MergePolicy::Auto, &["echo boom-in-the-suite >&2; exit 3"]);
    world.pass(red.clone());
    world.pass(red);
    assert!(
        world.forge.created.lock().unwrap().is_empty(),
        "no pull request"
    );
    let gates = full_gates(&world);
    assert_eq!(
        gates.len(),
        1,
        "the same head is not gated twice: {gates:?}"
    );
    assert!(!gates[0].0);
    let told = world.told();
    assert_eq!(told.len(), 1, "told once: {told:?}");
    assert!(
        told[0].contains("boom-in-the-suite") && told[0].contains("exited 3"),
        "{told:?}"
    );
    let state = world.state();
    assert!(state.escalations.is_empty(), "no card for the person");
    assert!(state.pr.is_none());
}

#[test]
fn a_new_head_after_a_failed_gate_is_gated_again_and_opens_when_green() {
    let world = World::new("version = 1\n");
    world.pass(config(MergePolicy::Auto, &["exit 1"]));
    assert!(world.forge.created.lock().unwrap().is_empty());
    // A fix lands on the integration branch.
    git(&world.repo, &["checkout", "-q", "integration/m9"]);
    std::fs::write(world.repo.join("fix.txt"), "fix\n").unwrap();
    git(&world.repo, &["add", "."]);
    git(&world.repo, &["commit", "-q", "-m", "fix"]);
    git(&world.repo, &["checkout", "-q", "main"]);
    world.pass(config(MergePolicy::Auto, &["true"]));
    assert_eq!(world.forge.created.lock().unwrap().len(), 1);
    assert_eq!(full_gates(&world).len(), 2);
}

#[test]
fn the_run_pull_request_opens_by_itself_under_the_only_merge_mode() {
    let world = World::new("version = 1\n");
    world.pass(config(MergePolicy::Checks, &["true"]));
    assert_eq!(world.forge.created.lock().unwrap().len(), 1);
    assert_eq!(full_gates(&world).len(), 1);
}

#[test]
fn a_run_whose_release_branch_is_its_target_has_no_pull_request_to_open() {
    // The release target is the integration branch itself: nothing to propose.
    let world = World::new("version = 1\n\n[tasks]\nrelease_target = \"integration/m9\"\n");
    world.pass(config(MergePolicy::Auto, &["true"]));
    assert!(world.forge.created.lock().unwrap().is_empty());
}
