//! The task routes: adding one, reading what its branch changed, and the
//! person's own verbs on it (`start`, `retry`, `stop`, `drop`, `accept`).
//!
//! One prepared service per test, driven through the router with
//! `tower::ServiceExt`. Nothing here needs a network, an agent or the Herdr
//! desktop: a start and a stop are the [`shprd_server::Engine`] closures, and a
//! test wires closures that record what they were asked for. The repository in
//! each test is a real git one, so the changes endpoint reads git exactly as it
//! does in a run, and git's own view is what the assertions compare against.
//!
//! Every child process gets its own HOME and no global git config, so a
//! developer's `~/.gitconfig` (signing, hooks) can never decide a test.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use shprd_core::event::{Actor, EventKind};
use shprd_core::log::{EventLog, SystemClock};
use shprd_server::{App, Engine};
use tempfile::TempDir;
use tower::ServiceExt;

/// The `Host` every fixture request is addressed to.
///
/// The gate refuses a request with no `Host` (`421`), so a test that drove the
/// router without one would be testing the refusal, not the route.
const HOST: &str = "127.0.0.1:18080";

/// The port the fixtures claim; no `Origin` is sent, so it is only a label.
const PORT: u16 = 18_120;

/// What an engine closure was asked for, in order.
type Calls = Arc<Mutex<Vec<(String, String)>>>;

/// One prepared service, with the directories it lives in kept alive.
struct Fixture {
    app: App,
    token: String,
    home: TempDir,
    repo: TempDir,
    _state: TempDir,
}

impl Fixture {
    /// A service over a new repository whose run has started.
    fn new() -> Fixture {
        let repo = TempDir::new().expect("repo dir");
        start_run(repo.path());
        Fixture::prepared(repo)
    }

    /// A service over `repo`, which the test has already written a log into.
    fn prepared(repo: TempDir) -> Fixture {
        let state = TempDir::new().expect("state dir");
        let home = TempDir::new().expect("home dir");
        fs::create_dir_all(repo.path().join(".shprd")).expect("the repo's .shprd");
        let app = App::prepare(repo.path(), PORT, &Actor::Human, state.path(), None)
            .expect("prepare")
            .with_home(home.path().to_path_buf());
        // Accept and override over the token also carry the web password (S34).
        shprd_remote::PasswordStore::new(state.path())
            .set_with_cost("shprd test password", 8, 1, 1)
            .expect("the password sets");
        let info = app.info();
        let token = fs::read_to_string(&info.token_path)
            .expect("the token file")
            .trim()
            .to_string();
        Fixture {
            app,
            token,
            home,
            repo,
            _state: state,
        }
    }

    /// The same service, with the person's settings file written.
    fn settings(self, text: &str) -> Fixture {
        let dir = self.home.path().join(".config").join("shprd");
        fs::create_dir_all(&dir).expect("the settings dir");
        fs::write(dir.join("settings.toml"), text).expect("the settings file");
        self
    }

    /// Sends one request through the router, with the token and a body.
    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        let mut request = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header("x-shprd-password", "shprd test password");
        if method != Method::GET {
            request = request.header("x-shprd", "1");
        }
        let request = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .expect("the request"),
            None => request.body(Body::empty()).expect("the request"),
        };
        let response = self.app.router().oneshot(request).await.expect("an answer");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("the body reads")
            .to_bytes();
        let body = if bytes.is_empty() {
            None
        } else {
            Some(serde_json::from_slice(&bytes).expect("the body is JSON"))
        };
        Reply { status, body }
    }

    /// A write without `x-shprd: 1`.
    async fn send_without_the_header(&self, method: Method, path: &str, body: Value) -> Reply {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .expect("the request");
        let response = self.app.router().oneshot(request).await.expect("an answer");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("the body reads")
            .to_bytes();
        Reply {
            status,
            body: Some(serde_json::from_slice(&bytes).expect("the body is JSON")),
        }
    }

    /// An action over the token with exactly these extra headers (no password
    /// unless one is named), as the desktop's mods send it.
    async fn act_with(&self, body: Value, extra: &[(&str, String)]) -> Reply {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri("/api/action")
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header("x-shprd", "1")
            .header(header::CONTENT_TYPE, "application/json");
        for (name, value) in extra {
            request = request.header(*name, value);
        }
        let request = request
            .body(Body::from(body.to_string()))
            .expect("the request");
        let response = self.app.router().oneshot(request).await.expect("an answer");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("the body reads")
            .to_bytes();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).ok(),
        }
    }

    /// Any route over the token with no password header.
    async fn act_with_path(&self, path: &str, body: Value, method: &str) -> Reply {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header("x-shprd", "1")
            .header(header::CONTENT_TYPE, "application/json");
        if method == "GET" {
            request = request.header("x-none", "1");
        }
        let request = request
            .body(Body::from(body.to_string()))
            .expect("the request");
        let response = self.app.router().oneshot(request).await.expect("an answer");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("the body reads")
            .to_bytes();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).ok(),
        }
    }

    /// `POST /api/action`, as a client sends it.
    async fn act(&self, body: Value) -> Reply {
        self.send(Method::POST, "/api/action", Some(body)).await
    }

    /// `POST /api/tasks`, as a client sends it.
    async fn add(&self, body: Value) -> Reply {
        self.send(Method::POST, "/api/tasks", Some(body)).await
    }

    /// Every event in the log, oldest first.
    fn events(&self) -> Vec<shprd_core::event::Event> {
        let path = self.repo.path().join(".shprd").join("events.jsonl");
        EventLog::read_all(&path).expect("read the log").events
    }
}

/// What a request answered.
struct Reply {
    status: StatusCode,
    body: Option<Value>,
}

impl Reply {
    fn json(&self) -> &Value {
        self.body.as_ref().expect("the reply carries a body")
    }

    fn code(&self) -> &str {
        self.json()["code"]
            .as_str()
            .expect("the reply names a code")
    }

    fn message(&self) -> &str {
        self.json()["message"]
            .as_str()
            .expect("the reply carries a message")
    }
}

/// Appends a run start to `repo`'s log, the way `shprd run start` does.
fn start_run(repo: &Path) {
    let path = repo.join(".shprd").join("events.jsonl");
    let mut log = EventLog::open(&path).expect("the log opens");
    log.append(
        Actor::Human,
        EventKind::RunStarted {
            run_id: "r1".to_string(),
            repo: repo.display().to_string(),
            base_branch: "main".to_string(),
            integration_branch: "integration/m10".to_string(),
        },
        &SystemClock,
    )
    .expect("the run starts");
}

/// Appends one event to a fixture's log, as a verb would.
fn append(fixture: &Fixture, kind: EventKind) {
    let path = fixture.repo.path().join(".shprd").join("events.jsonl");
    let mut log = EventLog::open(&path).expect("the log opens");
    log.append(Actor::Human, kind, &SystemClock)
        .expect("the event appends");
}

/// Runs one git command in `dir`, with a HOME and a config of its own.
fn git_out(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .expect("git runs");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn git(dir: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "shprd tests")
        .env("GIT_AUTHOR_EMAIL", "tests@example.invalid")
        .env("GIT_COMMITTER_NAME", "shprd tests")
        .env("GIT_COMMITTER_EMAIL", "tests@example.invalid")
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A repository with `main`, an `integration/m10` cut from it, and
/// `shprd/r1/T1` cut from the integration branch, plus the run and task the
/// service reads.
///
/// It is the shape the changes endpoint is about: the branch a task branched
/// from (the run's integration branch, not its base branch) and work on its own
/// branch, with one file added and one changed. Another task lands ahead of T1
/// while its card waits, so a diff against the wrong base is visible as files
/// that are not T1's.
fn with_a_task_branch() -> Fixture {
    with_a_task_branch_also_changing(&[])
}

/// [`with_a_task_branch`] whose task also commits `extra`, which its declared
/// paths do not name.
fn with_a_task_branch_also_changing(extra: &[&str]) -> Fixture {
    with_a_branch_for("T1", extra)
}

/// [`with_a_task_branch`] for the task `id` (e.g. `SHP-12`): its branch is `shprd/r1/<id>`.
fn with_a_branch_for(id: &str, extra: &[&str]) -> Fixture {
    with_a_declared_branch_for(id, extra, &[])
}

/// [`with_a_branch_for`] where the task also declares `declared` in its scope.
fn with_a_declared_branch_for(id: &str, extra: &[&str], declared: &[&str]) -> Fixture {
    let repo = TempDir::new().expect("repo dir");
    let root = repo.path().to_path_buf();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "shprd tests"]);
    git(&root, &["config", "user.email", "tests@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("kept.txt"), "one\ntwo\nthree\n").expect("a seed file");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "seed"]);
    git(&root, &["checkout", "-q", "-b", "integration/m10"]);
    git(&root, &["checkout", "-q", "-b", &format!("shprd/r1/{id}")]);
    fs::write(root.join("kept.txt"), "one\nTWO\nthree\nfour\n").expect("the change");
    fs::write(root.join("new.txt"), "hello\n").expect("a new file");
    for path in extra {
        fs::write(root.join(path), "changed by the task\n").expect("an extra file");
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "the task's work"]);
    git(&root, &["checkout", "-q", "integration/m10"]);
    // Another task lands after T1 was cut: its file is on the integration branch
    // but is not T1's work.
    fs::write(root.join("landed.txt"), "another task's work\n").expect("a landed file");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "another task landed"]);

    start_run(&root);
    let fixture = Fixture::prepared(repo);
    append(
        &fixture,
        EventKind::TaskAdded {
            task: id.to_string(),
            title: "a task with work".to_string(),
            scope: ["kept.txt", "new.txt"]
                .iter()
                .chain(declared)
                .map(|path| path.to_string())
                .collect(),
            acceptance: vec!["it works".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        },
    );
    append(
        &fixture,
        EventKind::Spawned {
            task: id.to_string(),
            attempt: 1,
            agent: "claude".to_string(),
            model: None,
            worktree: root.display().to_string(),
            branch: format!("shprd/r1/{id}"),
        },
    );
    // The attempt reports, so the task is a finished hand-in rather than work in
    // progress: exactly the state the accept card is read in.
    append(
        &fixture,
        EventKind::Reported {
            task: id.to_string(),
            attempt: 1,
            status: shprd_core::event::ReportStatus::Completed,
            summary: "changed the file and added one".to_string(),
            tests: vec!["cargo test --workspace: ok".to_string()],
            checks: vec![shprd_core::event::CheckReport::passed(
                "tests",
                "cargo test --workspace",
            )],
            changed_paths: vec!["kept.txt".to_string(), "new.txt".to_string()],
            // A hand-in that declared a path names its commit, as a real one does.
            commit: (!declared.is_empty())
                .then(|| git_out(&root, &["rev-parse", &format!("shprd/r1/{id}")])),
            skills_used: Vec::new(),
            proofs: Vec::new(),
        },
    );
    fixture
}

/// One task's row in a `/api/state` body, by id.
fn task_in(state: &Reply, id: &str) -> Value {
    assert_eq!(state.status, StatusCode::OK, "{:?}", state.body);
    state.json()["tasks"]
        .as_array()
        .expect("the tasks")
        .iter()
        .find(|task| task["id"] == json!(id))
        .unwrap_or_else(|| panic!("{id}'s row is on the board: {}", state.json()))
        .clone()
}

/// What the closures were asked for, as a copy: a guard never crosses an await.
fn calls(log: &Calls) -> Vec<(String, String)> {
    log.lock().expect("the lock").clone()
}

/// An engine whose closures record what they were asked for and answer `start`.
fn recording_engine(answer: Result<&'static str, &'static str>) -> (Engine, Calls, Calls) {
    let started: Calls = Arc::default();
    let stopped: Calls = Arc::default();
    let start_seen = Arc::clone(&started);
    let stop_seen = Arc::clone(&stopped);
    let engine = Engine::new(Arc::new(move |repo: &Path, task: &str| {
        start_seen
            .lock()
            .expect("the lock")
            .push((repo.display().to_string(), task.to_string()));
        answer.map(str::to_string).map_err(str::to_string)
    }))
    .with_stop(Arc::new(move |repo: &Path, task: &str| {
        stop_seen
            .lock()
            .expect("the lock")
            .push((repo.display().to_string(), task.to_string()));
        answer.map(|_| ()).map_err(str::to_string)
    }));
    (engine, started, stopped)
}

// -- POST /api/tasks -------------------------------------------------------

#[tokio::test]
async fn the_person_adds_a_task_and_it_gets_a_prefixed_number() {
    let fixture = Fixture::new();
    let reply = fixture
        .add(json!({
            "title": "Add the board's add-task form",
            "scope": ["host/herdr-desktop"],
            "acceptance": ["a person can add a task from the panel"],
        }))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert_eq!(reply.json()["ok"], json!(true));
    let task = &reply.json()["task"];
    let prefix = shprd_core::settings::task_id_prefix(None, fixture.repo.path());
    assert_eq!(task["id"], json!(format!("{prefix}-1")));
    assert_eq!(task["derived"]["status"], json!("to_do"));
    assert_eq!(task["scope"], json!(["host/herdr-desktop"]));

    // It is in the log the CLI reads, written as the person.
    let events = fixture.events();
    let added: Vec<&shprd_core::event::Event> = events
        .iter()
        .filter(|event| matches!(&event.kind, EventKind::TaskAdded { task, .. } if task.ends_with("-1")))
        .collect();
    assert_eq!(added.len(), 1, "one task, one event");
    assert_eq!(
        added[0].actor,
        Actor::Human,
        "a task added from a board is the person's own"
    );
}

#[tokio::test]
async fn the_board_adds_a_research_or_chat_task_and_labels_its_mode() {
    let fixture = Fixture::new();
    for (mode, id) in [("research", "R1"), ("chat", "C1")] {
        let reply = fixture
            .add(json!({
                "id": id,
                "title": "look into it",
                "acceptance": ["we know"],
                "mode": mode,
            }))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
        assert_eq!(reply.json()["task"]["mode"], json!(mode));
    }
    let code = fixture
        .add(json!({"id": "T1", "title": "t", "scope": ["a"], "acceptance": ["x"]}))
        .await;
    assert_eq!(code.json()["task"]["mode"], json!("code"));
    let modes: Vec<&str> = fixture
        .events()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::TaskModeSet { mode, .. } => Some(mode.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        modes,
        ["research", "chat"],
        "a code task records no mode event"
    );
}

#[tokio::test]
async fn two_tasks_with_one_title_are_two_numbered_tasks() {
    let fixture = Fixture::new();
    let body = json!({
        "title": "Tabs",
        "scope": ["a"],
        "acceptance": ["it works"],
    });
    let first = fixture.add(body.clone()).await;
    let prefix = shprd_core::settings::task_id_prefix(None, fixture.repo.path());
    assert_eq!(first.json()["task"]["id"], json!(format!("{prefix}-1")));
    let second = fixture.add(body).await;
    assert_eq!(second.status, StatusCode::OK, "{:?}", second.body);
    assert_eq!(second.json()["task"]["id"], json!(format!("{prefix}-2")));
}

#[tokio::test]
async fn a_caller_that_has_an_id_keeps_it_and_a_duplicate_is_refused() {
    let fixture = Fixture::new();
    let body = json!({
        "id": "M10.5",
        "title": "Mods B",
        "scope": ["host/"],
        "acceptance": ["it works"],
    });
    let first = fixture.add(body.clone()).await;
    assert_eq!(first.json()["task"]["id"], json!("M10.5"));
    let again = fixture.add(body).await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(again.code(), "refused");
    assert!(
        again.message().contains("M10.5"),
        "the refusal names the task: {}",
        again.message()
    );
}

#[tokio::test]
async fn adding_a_task_needs_the_write_header() {
    let fixture = Fixture::new();
    let reply = fixture
        .send_without_the_header(
            Method::POST,
            "/api/tasks",
            json!({"title": "x", "scope": ["a"], "acceptance": ["y"]}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.code(), "missing_header");
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TaskAdded { .. })),
        "nothing was written"
    );
}

#[tokio::test]
async fn a_task_with_no_paths_is_added() {
    let fixture = Fixture::new();
    let reply = fixture
        .add(json!({"title": "x", "scope": [], "acceptance": ["y"]}))
        .await;
    assert!(
        reply.status.is_success(),
        "{} {:?}",
        reply.status,
        reply.body
    );
    assert!(
        fixture
            .events()
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TaskAdded { .. })),
        "declared paths are an optional hint"
    );
}

#[tokio::test]
async fn a_task_with_no_title_or_acceptance_or_a_bad_path_is_refused() {
    for body in [
        json!({"title": "   ", "scope": ["a"], "acceptance": ["y"]}),
        json!({"title": "x", "scope": ["a"], "acceptance": []}),
        json!({"title": "x", "scope": ["../escape"], "acceptance": ["y"]}),
        // Not a task at all: no title field to complain about.
        json!({"scope": ["a"], "acceptance": ["y"]}),
    ] {
        let fixture = Fixture::new();
        let reply = fixture.add(body.clone()).await;
        assert!(
            reply.status == StatusCode::CONFLICT || reply.status == StatusCode::BAD_REQUEST,
            "{body} answered {} {:?}",
            reply.status,
            reply.body
        );
        assert!(
            !fixture
                .events()
                .iter()
                .any(|event| matches!(&event.kind, EventKind::TaskAdded { .. })),
            "{body} was refused and wrote nothing"
        );
    }
}

// -- GET /api/tasks/{id}/changes -------------------------------------------

#[tokio::test]
async fn the_changes_of_a_task_are_its_branch_against_its_base() {
    let fixture = with_a_task_branch();
    let reply = fixture
        .send(Method::GET, "/api/tasks/T1/changes", None)
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    let body = reply.json();
    assert_eq!(body["task"], json!("T1"));
    // The base is where the attempt was cut from — the run's integration branch,
    // not the branch the integration branch itself came from.
    assert_eq!(body["base"], json!("integration/m10"));
    assert_eq!(body["branch"], json!("shprd/r1/T1"));
    // The merge base is the seed commit both branches start at: the diff is the
    // task's own work, not everything that landed while it worked.
    let seed = {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "integration/m10~1"])
            .current_dir(fixture.repo.path())
            .env("HOME", fixture.repo.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git runs");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    assert_eq!(body["merge_base"], json!(seed));

    let files = body["files"].as_array().expect("the files");
    assert_eq!(files.len(), 2, "{files:?}");
    let new = files
        .iter()
        .find(|file| file["path"] == json!("new.txt"))
        .expect("the new file");
    assert_eq!(new["added"], json!(1));
    assert_eq!(new["deleted"], json!(0));
    assert_eq!(new["binary"], json!(false));
    let kept = files
        .iter()
        .find(|file| file["path"] == json!("kept.txt"))
        .expect("the changed file");
    assert_eq!(kept["added"], json!(2), "TWO and four");
    assert_eq!(kept["deleted"], json!(1), "two");
    assert_eq!(body["added"], json!(3));
    assert_eq!(body["deleted"], json!(1));
    // The commits the branch holds past the merge base, newest first.
    let listed = body["commits"].as_array().expect("the commits");
    assert_eq!(
        body["commit_count"],
        json!(listed.len()),
        "the count covers what is listed here"
    );
    assert!(!listed.is_empty(), "the branch has work on it");
    assert!(listed[0]["sha"].as_str().is_some_and(|sha| !sha.is_empty()));
    assert!(listed[0]["subject"].is_string());
}

/// Bug 8 of the M10 gate: another task lands on the integration branch after
/// this one branched, and the card must still list only this task's files.
#[tokio::test]
async fn changes_after_another_task_landed_list_only_this_tasks_files() {
    let fixture = with_a_task_branch();
    // The integration branch has moved ahead of T1's cut point.
    let landed = {
        let out = std::process::Command::new("git")
            .args(["show", "--name-only", "--format=", "integration/m10"])
            .current_dir(fixture.repo.path())
            .env("HOME", fixture.repo.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git runs");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    assert_eq!(
        landed, "landed.txt",
        "another task's file is ahead on the base"
    );

    let reply = fixture
        .send(Method::GET, "/api/tasks/T1/changes", None)
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    let body = reply.json();
    let paths: Vec<&str> = body["files"]
        .as_array()
        .expect("the files")
        .iter()
        .map(|file| file["path"].as_str().expect("a path"))
        .collect();
    assert_eq!(paths, vec!["kept.txt", "new.txt"], "{body}");
    assert!(
        !paths.contains(&"landed.txt"),
        "the card lists the other task's file: {body}"
    );
}

/// A task that merged the integration branch after another task landed on it
/// is measured from that merge, so the card shows only its own files.
#[tokio::test]
async fn changes_of_a_task_that_merged_the_moved_base_list_only_its_own_files() {
    let fixture = with_a_task_branch();
    let root = fixture.repo.path().to_path_buf();
    git(&root, &["checkout", "-q", "shprd/r1/T1"]);
    git(
        &root,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge base",
            "integration/m10",
        ],
    );
    git(&root, &["checkout", "-q", "integration/m10"]);
    fs::write(root.join("later.txt"), "later\n").expect("a later file");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "landed after the merge"]);

    let reply = fixture
        .send(Method::GET, "/api/tasks/T1/changes", None)
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    let body = reply.json();
    let paths: Vec<&str> = body["files"]
        .as_array()
        .expect("the files")
        .iter()
        .map(|file| file["path"].as_str().expect("a path"))
        .collect();
    assert_eq!(paths, vec!["kept.txt", "new.txt"], "{body}");
}

#[tokio::test]
async fn a_task_with_no_attempt_has_nothing_to_compare() {
    let fixture = Fixture::new();
    let added = fixture
        .add(json!({"id": "fresh", "title": "fresh", "scope": ["a"], "acceptance": ["y"]}))
        .await;
    assert_eq!(added.status, StatusCode::OK);
    let reply = fixture
        .send(Method::GET, "/api/tasks/fresh/changes", None)
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert_eq!(reply.code(), "refused");
    assert!(
        reply.message().contains("no attempt"),
        "the refusal says why: {}",
        reply.message()
    );
}

#[tokio::test]
async fn the_changes_of_an_unknown_task_are_a_typed_404() {
    let fixture = Fixture::new();
    let reply = fixture
        .send(Method::GET, "/api/tasks/no-such-task/changes", None)
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.code(), "unknown_task");
}

#[tokio::test]
async fn a_branch_that_is_gone_is_refused_rather_than_answered_empty() {
    let fixture = with_a_task_branch();
    git(
        fixture.repo.path(),
        &["branch", "-m", "shprd/r1/T1", "elsewhere"],
    );
    let reply = fixture
        .send(Method::GET, "/api/tasks/T1/changes", None)
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert_eq!(reply.code(), "refused");
    assert!(
        reply.message().contains("shprd/r1/T1"),
        "the refusal names the branch: {}",
        reply.message()
    );
}

// -- the person's verbs on a task ------------------------------------------

#[tokio::test]
async fn a_start_and_a_retry_go_through_the_engines_spawn_path() {
    let fixture = with_a_task_branch();
    let (engine, started, _) = recording_engine(Ok("started the worker"));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let start = fixture
        .act(json!({"kind": "task.start", "task": "T1"}))
        .await;
    assert_eq!(start.status, StatusCode::OK, "{:?}", start.body);
    assert_eq!(start.json()["task"]["id"], json!("T1"));
    // The engine is the same spawn path the CLI has: it was asked for the repo
    // and the task, and nothing was invented here.
    let seen = calls(&started);
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1, "T1");
    assert_eq!(seen[0].0, fixture.repo.path().display().to_string());

    let retry = fixture
        .act(json!({"kind": "task.retry", "task": "T1"}))
        .await;
    assert_eq!(retry.status, StatusCode::OK, "{:?}", retry.body);
    assert_eq!(calls(&started).len(), 2, "a retry is the same spawn path");
}

#[tokio::test]
async fn a_start_without_an_engine_is_refused_and_says_why() {
    let fixture = Fixture::new();
    let reply = fixture
        .act(json!({"kind": "task.start", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert_eq!(reply.code(), "refused");
    assert!(
        reply.message().contains("without a host"),
        "the refusal says why: {}",
        reply.message()
    );
}

#[tokio::test]
async fn an_engine_failure_is_the_persons_refusal() {
    let fixture = Fixture::new();
    let (engine, _, _) = recording_engine(Err("no installed worker CLI: pass --agent"));
    let reply = fixture
        .app
        .with_engine(engine)
        .router()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/action")
                .header(header::HOST, HOST)
                .header(header::AUTHORIZATION, format!("Bearer {}", fixture.token))
                .header("x-shprd", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"kind": "task.start", "task": "T1"}).to_string(),
                ))
                .expect("the request"),
        )
        .await
        .expect("an answer");
    let status = reply.status();
    let bytes = reply
        .into_body()
        .collect()
        .await
        .expect("the body reads")
        .to_bytes();
    let body: Value = serde_json::from_slice(&bytes).expect("JSON");
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], json!("refused"));
    assert!(
        body["message"]
            .as_str()
            .expect("a message")
            .contains("no installed worker CLI"),
        "{body}"
    );
}

#[tokio::test]
async fn a_stop_closes_the_tasks_space_and_an_unknown_task_is_a_404() {
    let fixture = with_a_task_branch();
    let (engine, _, stopped) = recording_engine(Ok("closed the space"));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let stop = fixture
        .act(json!({"kind": "task.stop", "task": "T1"}))
        .await;
    assert_eq!(stop.status, StatusCode::OK, "{:?}", stop.body);
    assert_eq!(calls(&stopped).len(), 1);
    let unknown = fixture
        .act(json!({"kind": "task.stop", "task": "T9"}))
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.code(), "unknown_task");
    assert_eq!(
        calls(&stopped).len(),
        1,
        "nothing was closed for a task the run does not hold"
    );
}

/// A service over a repository whose one task has a spawned attempt and no
/// report: exactly the state a person's Stop is pressed in.
fn with_a_working_task() -> Fixture {
    let repo = TempDir::new().expect("repo dir");
    start_run(repo.path());
    let fixture = Fixture::prepared(repo);
    append(
        &fixture,
        EventKind::TaskAdded {
            task: "T1".to_string(),
            title: "a task at work".to_string(),
            scope: vec!["kept.txt".to_string()],
            acceptance: vec!["it works".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        },
    );
    append(
        &fixture,
        EventKind::Spawned {
            task: "T1".to_string(),
            attempt: 1,
            agent: "claude".to_string(),
            model: None,
            worktree: "/wt/r1/T1".to_string(),
            branch: "shprd/r1/T1".to_string(),
        },
    );
    fixture
}

#[tokio::test]
async fn a_reopen_moves_a_handed_in_task_back_to_working_and_refuses_a_working_one() {
    let fixture = with_a_working_task();
    // A task that is still working is already open.
    let early = fixture
        .act(json!({"kind": "task.reopen", "task": "T1"}))
        .await;
    assert_eq!(early.status, StatusCode::CONFLICT, "{:?}", early.body);
    assert_eq!(early.code(), "refused");

    append(
        &fixture,
        EventKind::Reported {
            task: "T1".to_string(),
            attempt: 1,
            status: shprd_core::event::ReportStatus::Completed,
            summary: "done".to_string(),
            tests: Vec::new(),
            checks: vec![shprd_core::event::CheckReport {
                gate: "unit".to_string(),
                command: "cargo test".to_string(),
                exit_code: Some(0),
                output_tail: String::new(),
                pre_existing: None,
            }],
            changed_paths: vec!["kept.txt".to_string()],
            commit: None,
            skills_used: Vec::new(),
            proofs: Vec::new(),
        },
    );
    let reopened = fixture
        .act(json!({"kind": "task.reopen", "task": "T1"}))
        .await;
    assert_eq!(reopened.status, StatusCode::OK, "{:?}", reopened.body);
    assert_eq!(reopened.json()["task"]["status"], json!("queued"));
    let recorded = fixture
        .events()
        .into_iter()
        .find_map(|event| match event.kind {
            EventKind::TaskReopened { task, attempt } => Some((event.actor, task, attempt)),
            _ => None,
        })
        .expect("the reopen is recorded");
    assert_eq!(recorded, (Actor::Human, "T1".to_string(), 1));

    let unknown = fixture
        .act(json!({"kind": "task.reopen", "task": "nope"}))
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{:?}", unknown.body);
}

#[tokio::test]
async fn a_reopen_starts_an_agent_on_the_task_and_a_start_that_fails_does_not_undo_it() {
    for (answer, label) in [(Ok("started"), "starts"), (Err("no slot"), "fails")] {
        let fixture = with_a_working_task();
        append(
            &fixture,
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
        );
        let (engine, started, _) = recording_engine(answer);
        let fixture = Fixture {
            app: fixture.app.with_engine(engine),
            ..fixture
        };
        let reopened = fixture
            .act(json!({"kind": "task.reopen", "task": "T1"}))
            .await;
        assert_eq!(
            reopened.status,
            StatusCode::OK,
            "{label}: {:?}",
            reopened.body
        );
        assert_eq!(
            calls(&started)
                .iter()
                .map(|(_, task)| task.as_str())
                .collect::<Vec<_>>(),
            vec!["T1"],
            "{label}: the reopen asks the host for an agent on the task"
        );
        assert!(
            fixture
                .events()
                .into_iter()
                .any(|event| matches!(event.kind, EventKind::TaskReopened { .. })),
            "{label}: the reopen is recorded"
        );
        // No agent was recorded as started, so the board must not read Working:
        // the task waits Queued and the next pass retries the start.
        let state = shprd_core::state::RunState::fold(&fixture.events()).expect("the log folds");
        assert_eq!(
            state.tasks.get("T1").map(|task| task.status),
            Some(shprd_core::state::TaskStatus::Queued),
            "{label}: a reopen with no agent yet is not Working"
        );
    }
}

#[tokio::test]
async fn a_reopen_whose_worker_is_still_live_starts_no_second_agent() {
    let fixture = with_a_working_task();
    append(
        &fixture,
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
    );
    let (engine, started, _) = recording_engine(Ok("started"));
    let engine = engine.with_live_check(Arc::new(|_| Some(["T1".to_string()].into())));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let reopened = fixture
        .act(json!({"kind": "task.reopen", "task": "T1"}))
        .await;
    assert_eq!(reopened.status, StatusCode::OK, "{:?}", reopened.body);
    assert!(calls(&started).is_empty(), "no second agent is started");
    assert!(
        fixture
            .events()
            .into_iter()
            .any(|event| matches!(event.kind, EventKind::TaskReopened { .. })),
        "the reopen is recorded"
    );
}

#[tokio::test]
async fn a_reopen_closes_the_proposal_card_that_asked_for_it() {
    let fixture = with_a_working_task();
    append(
        &fixture,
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
    );
    append(
        &fixture,
        EventKind::AskRaised {
            task: "T1".to_string(),
            ask: "propose-reopen-1".to_string(),
            ask_kind: shprd_core::ask::AskKind::Question,
            text: "reopen T1?\nreason: more to do".to_string(),
            options: vec!["confirm reopen".to_string(), "leave it".to_string()],
            created_at_ms: 1,
            expires_at_ms: None,
        },
    );
    let reopened = fixture
        .act(json!({"kind": "task.reopen", "task": "T1"}))
        .await;
    assert_eq!(reopened.status, StatusCode::OK, "{:?}", reopened.body);
    let state = shprd_core::state::RunState::fold(&fixture.events()).expect("the log folds");
    let card = state
        .asks
        .get(&("T1".to_string(), "propose-reopen-1".to_string()))
        .expect("the card");
    assert!(card.answer.is_some(), "the card is closed: {card:?}");
}

#[tokio::test]
async fn a_resend_delivers_the_brief_again_and_clears_the_lost_brief_card() {
    let fixture = with_a_working_task();
    append(
        &fixture,
        EventKind::Escalated {
            task: Some("T1".to_string()),
            body: "brief not delivered".to_string(),
            default_action: "resend the brief".to_string(),
        },
    );
    let sent: Calls = Arc::default();
    let seen = Arc::clone(&sent);
    let engine = Engine::new(Arc::new(|_repo: &Path, _task: &str| Ok(String::new()))).with_resend(
        Arc::new(move |repo: &Path, task: &str| {
            seen.lock()
                .expect("the lock")
                .push((repo.display().to_string(), task.to_string()));
            Ok("delivered".to_string())
        }),
    );
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let before = fixture.send(Method::GET, "/api/state", None).await;
    assert_eq!(before.json()["needs"].as_array().map(Vec::len), Some(1));
    let reply = fixture
        .act(json!({"kind": "task.resend_brief", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert_eq!(calls(&sent).len(), 1);
    let after = fixture.send(Method::GET, "/api/state", None).await;
    assert_eq!(
        after.json()["needs"].as_array().map(Vec::len),
        Some(0),
        "the card clears once the brief went: {}",
        after.json()
    );
    let unknown = fixture
        .act(json!({"kind": "task.resend_brief", "task": "T9"}))
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_resend_without_a_host_is_refused_and_the_card_stays() {
    let fixture = with_a_working_task();
    append(
        &fixture,
        EventKind::Escalated {
            task: Some("T1".to_string()),
            body: "brief not delivered".to_string(),
            default_action: "resend the brief".to_string(),
        },
    );
    let (engine, _, _) = recording_engine(Ok("x"));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let reply = fixture
        .act(json!({"kind": "task.resend_brief", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
    let after = fixture.send(Method::GET, "/api/state", None).await;
    assert_eq!(after.json()["needs"].as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn retry_review_without_a_host_is_refused_and_an_unknown_task_is_not_found() {
    // SHPR-83: the card "review kickoff not delivered" has a Retry review button
    // (`task.review_again`); a service without a host says so, and a task nobody added is unknown.
    let fixture = with_a_working_task();
    let reply = fixture
        .act(json!({"kind": "task.review_again", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
    let (engine, _, _) = recording_engine(Ok("x"));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let reply = fixture
        .act(json!({"kind": "task.review_again", "task": "T9"}))
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{:?}", reply.body);
    // With a host that starts the review, the press is accepted.
    let (engine, _, _) = recording_engine(Ok("x"));
    let engine = engine.with_review_again(Arc::new(|_repo: &Path, _task: &str| {
        Ok("started a review".to_string())
    }));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let reply = fixture
        .act(json!({"kind": "task.review_again", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
}

#[tokio::test]
async fn a_stop_of_a_working_task_moves_to_needs_you_and_a_retry_is_allowed() {
    // Bug 1 of the M10 gate: the stop closed the space and wrote nothing, so the
    // task read Working for ever and every retry was refused with "attempt 1
    // cannot be archived and replaced until it fails or is integrated".
    let fixture = with_a_working_task();
    let (engine, started, stopped) = recording_engine(Ok("closed the space"));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let before = fixture.send(Method::GET, "/api/state", None).await;
    assert_eq!(before.status, StatusCode::OK, "{:?}", before.body);
    assert_eq!(
        task_in(&before, "T1")["derived"]["status"],
        json!("working"),
        "a spawned task reads working: {}",
        before.json()
    );

    let stop = fixture
        .act(json!({"kind": "task.stop", "task": "T1"}))
        .await;
    assert_eq!(stop.status, StatusCode::OK, "{:?}", stop.body);
    assert_eq!(calls(&stopped).len(), 1, "the space was closed once");
    // It reads *Needs you · Agent stopped*, Shepherdr's words for a task with no
    // agent left (M7a §5, `agents.py:170`).
    assert_eq!(stop.json()["task"]["derived"]["status"], json!("needs_you"));
    assert_eq!(stop.json()["task"]["derived"]["need"], json!("stopped"));
    assert_eq!(
        stop.json()["task"]["derived"]["reason"],
        json!("Agent stopped")
    );
    // The stored state is the one a retry may replace, which is what makes the
    // row's own Retry verb work again.
    assert_eq!(stop.json()["task"]["status"], json!("failed"));

    // A retry is the engine's spawn path, and it is no longer refused.
    let retry = fixture
        .act(json!({"kind": "task.retry", "task": "T1"}))
        .await;
    assert_eq!(retry.status, StatusCode::OK, "{:?}", retry.body);
    assert_eq!(calls(&started).len(), 1, "a retry is the spawn path");

    // The stop is in the log, as the person's own act.
    let recorded = fixture
        .events()
        .into_iter()
        .find_map(|event| match event.kind {
            EventKind::TaskStopped { task, attempt } => Some((event.actor, task, attempt)),
            _ => None,
        })
        .expect("the stop is recorded");
    assert_eq!(recorded.0, Actor::Human);
    assert_eq!(recorded.1, "T1");
    assert_eq!(recorded.2, 1);
}

#[tokio::test]
async fn a_second_stop_is_refused_with_its_reason() {
    let fixture = with_a_working_task();
    let (engine, _, stopped) = recording_engine(Ok("closed the space"));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let first = fixture
        .act(json!({"kind": "task.stop", "task": "T1"}))
        .await;
    assert_eq!(first.status, StatusCode::OK, "{:?}", first.body);

    let again = fixture
        .act(json!({"kind": "task.stop", "task": "T1"}))
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT, "{:?}", again.body);
    assert_eq!(again.code(), "refused");
    assert!(
        again.message().contains("already stopped"),
        "the refusal says why: {}",
        again.message()
    );
    assert!(
        again.message().contains("task.retry"),
        "and what to do instead: {}",
        again.message()
    );
    assert_eq!(
        calls(&stopped).len(),
        1,
        "a refused stop closes nothing: the host is not touched"
    );
    // One event, not two: the refused press wrote nothing.
    assert_eq!(
        fixture
            .events()
            .iter()
            .filter(|event| matches!(event.kind, EventKind::TaskStopped { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn a_stop_of_a_task_nobody_started_is_refused() {
    let fixture = Fixture::new();
    fixture
        .add(json!({"id": "not-started", "title": "not started", "scope": ["a"], "acceptance": ["y"]}))
        .await;
    let (engine, _, stopped) = recording_engine(Ok("closed the space"));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let reply = fixture
        .act(json!({"kind": "task.stop", "task": "not-started"}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
    assert!(
        reply.message().contains("nothing has been started"),
        "the refusal says why: {}",
        reply.message()
    );
    assert_eq!(calls(&stopped).len(), 0, "nothing was closed");
}

#[tokio::test]
async fn a_stopped_task_reads_the_same_from_the_cli_and_the_board() {
    // The one thing two readers must not disagree about: `shprd status` derives
    // from the fold alone, and the board reads the snapshot. A stopped attempt
    // carries the fact, so both say *Agent stopped*.
    let fixture = with_a_working_task();
    let (engine, _, _) = recording_engine(Ok("closed the space"));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let stop = fixture
        .act(json!({"kind": "task.stop", "task": "T1"}))
        .await;
    assert_eq!(stop.status, StatusCode::OK, "{:?}", stop.body);

    let events = fixture.events();
    let state = shprd_core::state::RunState::fold(&events).expect("the log folds");
    let reading =
        shprd_views::status::reading(&state, "T1", 1_700_000_000_000).expect("the task reads");
    assert_eq!(
        reading.needs,
        Some(shprd_views::derived::Need::Stopped),
        "the CLI's reader says the same: {reading:?}"
    );
    assert_eq!(reading.reason.as_deref(), Some("Agent stopped"));
}

#[tokio::test]
async fn dropping_a_task_records_the_persons_reason_once() {
    let fixture = Fixture::new();
    let add = fixture
        .add(
            json!({"id": "not-needed", "title": "not needed", "scope": ["a"], "acceptance": ["y"]}),
        )
        .await;
    assert_eq!(add.status, StatusCode::OK);
    let drop = fixture
        .act(json!({
            "kind": "task.drop",
            "task": "not-needed",
            "reason": "the scope moved to another task",
        }))
        .await;
    assert_eq!(drop.status, StatusCode::OK, "{:?}", drop.body);
    assert_eq!(drop.json()["task"]["status"], json!("dropped"));
    assert_eq!(
        drop.json()["task"]["dropped_reason"],
        json!("the scope moved to another task")
    );
    // A second drop is a wrong state, and the task stays as it was.
    let again = fixture
        .act(json!({"kind": "task.drop", "task": "not-needed", "reason": "again"}))
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(again.code(), "refused");
}

#[tokio::test]
async fn dropping_many_tasks_takes_one_reason_and_skips_the_ones_it_cannot() {
    let fixture = Fixture::new();
    for (title, scope) in [("old one", "a"), ("old two", "b"), ("new one", "c")] {
        let add = fixture
            .add(json!({"id": title.replace(' ', "-"), "title": title, "scope": [scope], "acceptance": ["y"]}))
            .await;
        assert_eq!(add.status, StatusCode::OK);
    }
    // One of the three is already dropped: it is skipped, not a failure.
    fixture
        .act(json!({"kind": "task.drop", "task": "old-two", "reason": "first"}))
        .await;
    let reply = fixture
        .act(json!({
            "kind": "task.drop_many",
            "tasks": ["old-one", "old-two", "no-such-task", "old-one"],
            "reason": "an earlier session's leftovers",
        }))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert_eq!(reply.json()["dropped"], json!(["old-one"]));
    let skipped = reply.json()["skipped"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(skipped.len(), 2, "{skipped:?}");
    let state = fixture
        .send(Method::GET, "/api/state", None)
        .await
        .json()
        .clone();
    let status = |id: &str| {
        state["tasks"]
            .as_array()
            .and_then(|tasks| tasks.iter().find(|t| t["id"] == json!(id)))
            .map(|t| t["status"].clone())
    };
    assert_eq!(status("old-one"), Some(json!("dropped")));
    assert_eq!(status("new-one"), Some(json!("queued")), "untouched");
    // Nothing droppable at all is a refusal, never a quiet success.
    let none = fixture
        .act(json!({"kind": "task.drop_many", "tasks": ["old-one"], "reason": "again"}))
        .await;
    assert_eq!(none.status, StatusCode::CONFLICT);
    assert_eq!(none.code(), "refused");
    // A missing reason is refused before anything is dropped.
    let blank = fixture
        .act(json!({"kind": "task.drop_many", "tasks": ["new-one"], "reason": " "}))
        .await;
    assert_eq!(blank.status, StatusCode::CONFLICT);
    let empty = fixture
        .act(json!({"kind": "task.drop_many", "tasks": [], "reason": "x"}))
        .await;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_task_says_when_it_was_added_and_last_touched() {
    let fixture = Fixture::new();
    fixture
        .add(json!({"title": "dated task", "scope": ["a"], "acceptance": ["y"]}))
        .await;
    let state = fixture
        .send(Method::GET, "/api/state", None)
        .await
        .json()
        .clone();
    let task = &state["tasks"][0];
    assert!(task["added_at_ms"].as_u64().unwrap_or(0) > 0, "{task}");
    assert!(
        task["touched_at_ms"].as_u64().unwrap_or(0) >= task["added_at_ms"].as_u64().unwrap_or(0)
    );
}

#[tokio::test]
async fn a_drop_with_no_reason_is_refused() {
    let fixture = Fixture::new();
    fixture
        .add(json!({"title": "some task", "scope": ["a"], "acceptance": ["y"]}))
        .await;
    let reply = fixture
        .act(json!({"kind": "task.drop", "task": "some-task", "reason": "  "}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert_eq!(reply.code(), "refused");
}

#[tokio::test]
async fn accepting_a_task_pins_the_head_its_branch_is_at() {
    let fixture = passed(with_a_task_branch());
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    let tip = {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "shprd/r1/T1"])
            .current_dir(fixture.repo.path())
            .env("HOME", fixture.repo.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git runs");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let approved = fixture
        .events()
        .into_iter()
        .find_map(|event| match event.kind {
            EventKind::TaskApproved {
                task,
                number,
                head_sha,
            } => Some((task, number, head_sha)),
            _ => None,
        })
        .expect("the approval was recorded");
    assert_eq!(approved.0, "T1");
    assert_eq!(approved.1, 0, "a local landing has no pull request number");
    assert_eq!(
        approved.2, tip,
        "the approval names the commit it was given for"
    );
}

/// An accepted task joins the landing queue: the board shows its place, and a
/// second press on it is no refusal and records nothing more.
#[tokio::test]
async fn an_accepted_task_joins_the_landing_queue_and_accepting_again_is_no_refusal() {
    let fixture = passed(with_a_task_branch()).settings("[tasks]\nmerge = \"ask\"\n");
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    let again = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(again.status, StatusCode::OK, "{:?}", again.body);
    let approvals = fixture
        .events()
        .iter()
        .filter(|event| matches!(&event.kind, EventKind::TaskApproved { .. }))
        .count();
    assert_eq!(approvals, 1, "the second press recorded nothing");
    let state = fixture.send(Method::GET, "/api/state", None).await;
    let task = task_in(&state, "T1");
    assert_eq!(task["landing_place"], json!(1), "{task}");
    assert_eq!(task["landing_total"], json!(1), "{task}");
    assert_eq!(task["derived"]["reason"], json!("Landing 1 of 1"), "{task}");
}

/// SHP-93: Accept decides from the tip it reads and the log, never from a forge
/// head remembered by an earlier pass. A fresh service (a restart: no pass has
/// run, nothing is remembered) refuses a tip past the review and writes
/// nothing, and takes the reviewed tip.
#[tokio::test]
async fn after_a_restart_accept_refuses_a_tip_past_its_review_and_writes_nothing() {
    let fixture = passed(with_a_task_branch()).settings("[tasks]\nmerge = \"ask\"\n");
    let root = fixture.repo.path().to_path_buf();
    // The worker commits again after the review, then exits.
    fs::write(root.join("new.txt"), "hello, unreviewed\n").expect("a later change");
    git(&root, &["commit", "-q", "-am", "after the review"]);
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
    assert!(
        reply.message().contains("commits after its review"),
        "the refusal says why: {}",
        reply.message()
    );
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TaskApproved { .. })),
        "nothing was written"
    );
    // The board agrees: the task is the person's (held), with no Accept to
    // press, and says why.
    let state = fixture.send(Method::GET, "/api/state", None).await;
    let task = task_in(&state, "T1");
    assert_eq!(task["derived"]["for_you"], json!(true), "{task}");
    assert_eq!(task["awaits_accept"], json!(false), "{task}");
    assert!(
        task["accept_blocked"]
            .as_str()
            .is_some_and(|why| why.contains("commits after its review")),
        "{task}"
    );

    // Back at the reviewed commit, the same fresh service takes the Accept.
    git(&root, &["reset", "-q", "--hard", "HEAD~1"]);
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
}

/// SHP-60 (SHP-56's case): a task passed review, the base moved, shprd merged
/// the base into the task's branch, and the base moved again. The merge is not
/// work nobody reviewed, so Accept takes the task at the merged tip.
#[tokio::test]
async fn accept_takes_a_tip_that_is_only_shprds_own_merge_of_the_base() {
    let fixture = passed(with_a_task_branch()).settings("[tasks]\nmerge = \"ask\"\n");
    let root = fixture.repo.path().to_path_buf();
    git(
        &root,
        &["merge", "-q", "--no-ff", "--no-edit", "integration/m10"],
    );
    // The base moves again after the merge: its name no longer says what was merged.
    git(&root, &["checkout", "-q", "integration/m10"]);
    fs::write(root.join("later.txt"), "later\n").expect("a later base change");
    git(&root, &["add", "later.txt"]);
    git(&root, &["commit", "-q", "-m", "base moves on"]);
    git(&root, &["checkout", "-q", "shprd/r1/T1"]);
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert!(
        fixture
            .events()
            .iter()
            .any(|event| matches!(&event.kind, EventKind::ReviewRepinned { .. })),
        "the move of the reviewed commit is on the log"
    );
}

/// SHP-76 (SHP-73's case): a task passed review, failed its landing check, was
/// given an override, and then shprd brought the base into its branch. That
/// update is not new work, so Accept takes the task at the updated tip.
#[tokio::test]
async fn accept_takes_an_overridden_task_whose_branch_only_got_the_base_merged() {
    let fixture = passed(with_a_task_branch()).settings("[tasks]\nmerge = \"ask\"\n");
    let root = fixture.repo.path().to_path_buf();
    let path = root.join(".shprd").join("events.jsonl");
    let mut log = EventLog::open(&path).expect("the log opens");
    log.append(
        Actor::Engine,
        EventKind::GateFailed {
            task: "T1".to_string(),
            attempt: 1,
            gate: shprd_core::rules::CI_FAILED_GATE.to_string(),
            findings: Vec::new(),
            source: None,
        },
        &SystemClock,
    )
    .expect("the failure appends");
    log.append(
        Actor::Human,
        EventKind::Override {
            task: "T1".to_string(),
            rule: shprd_core::rules::INTEGRATE_AFTER_FAILED_GATE.to_string(),
            reason: "shprd test: flaky".to_string(),
            attempt: None,
            gate: None,
        },
        &SystemClock,
    )
    .expect("the override appends");
    git(
        &root,
        &["merge", "-q", "--no-ff", "--no-edit", "integration/m10"],
    );
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert!(
        fixture
            .events()
            .iter()
            .any(|event| matches!(&event.kind, EventKind::ReviewRepinned { .. })),
        "the move of the reviewed commit is on the log"
    );
}

/// SHP-60: a worker's own commit after the merge is still refused, in words.
#[tokio::test]
async fn accept_still_refuses_a_workers_commit_after_the_base_merge() {
    let fixture = passed(with_a_task_branch()).settings("[tasks]\nmerge = \"ask\"\n");
    let root = fixture.repo.path().to_path_buf();
    git(
        &root,
        &["merge", "-q", "--no-ff", "--no-edit", "integration/m10"],
    );
    fs::write(root.join("new.txt"), "hello, unreviewed\n").expect("a later change");
    git(&root, &["commit", "-q", "-am", "after the review"]);
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
    assert!(
        reply.message().contains("commits after its review"),
        "{}",
        reply.message()
    );
}

/// A task whose review has not passed has nothing a reviewer saw to accept.
#[tokio::test]
async fn accepting_a_task_before_its_review_passed_is_refused() {
    let fixture = with_a_task_branch().settings("[tasks]\nmerge = \"ask\"\n");
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TaskApproved { .. })),
        "nothing was written"
    );
}

#[tokio::test]
async fn accepting_a_task_with_no_attempt_is_refused() {
    let fixture = Fixture::new();
    fixture
        .add(json!({"id": "fresh", "title": "fresh", "scope": ["a"], "acceptance": ["y"]}))
        .await;
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "fresh"}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert!(
        reply.message().contains("no attempt"),
        "the refusal says why: {}",
        reply.message()
    );
}

#[tokio::test]
async fn accepting_is_refused_where_nothing_waits_for_an_acceptance() {
    let fixture = passed(with_a_task_branch()).settings("[tasks]\nmerge = \"auto\"\n");
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
    assert_eq!(reply.code(), "refused");
    assert!(
        reply.message().contains("tasks.merge"),
        "the refusal names the setting: {}",
        reply.message()
    );
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TaskApproved { .. })),
        "nothing was written"
    );
}

#[tokio::test]
async fn a_task_flagged_for_a_protected_path_is_accepted_under_auto_and_its_card_says_why() {
    let fixture = passed(with_a_task_branch_also_changing(&["AGENTS.md"]))
        .settings("[tasks]\nmerge = \"auto\"\n");
    let changes = fixture
        .send(Method::GET, "/api/tasks/T1/changes", None)
        .await;
    assert_eq!(changes.status, StatusCode::OK, "{:?}", changes.body);
    assert_eq!(changes.json()["protected"], json!(["AGENTS.md"]));
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert!(
        fixture
            .events()
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TaskApproved { .. })),
        "the person's Accept is recorded"
    );
}

/// Passes T1's independent review, so it is Ready to land: the state the land
/// step reads.
fn passed(fixture: Fixture) -> Fixture {
    passed_id(fixture, "T1")
}

/// Passes task `id`'s independent review at its branch's tip, and checks that
/// branch out in the repository (the attempt's worktree in these fixtures), so
/// the tip a landing reads is the commit the review saw.
fn passed_id(fixture: Fixture, id: &str) -> Fixture {
    let branch = format!("shprd/r1/{id}");
    git(fixture.repo.path(), &["checkout", "-q", &branch]);
    let head = git_out(fixture.repo.path(), &["rev-parse", &branch]);
    let path = fixture.repo.path().join(".shprd").join("events.jsonl");
    let mut log = EventLog::open(&path).expect("the log opens");
    let request = log
        .append(
            Actor::Engine,
            EventKind::ReviewRequested {
                task: id.to_string(),
                attempt: 1,
                reviewer: "codex".to_string(),
                degraded: false,
                note: None,
                head: Some(head),
            },
            &SystemClock,
        )
        .expect("the request appends");
    log.append(
        Actor::Engine,
        EventKind::GatePassed {
            task: id.to_string(),
            attempt: 1,
            gate: shprd_core::gate::REVIEW_GATE.to_string(),
            findings: Vec::new(),
            source: Some(shprd_core::event::ReviewSource {
                reviewer: "codex".to_string(),
                findings_sha256: "0".repeat(64),
                request_seq: request.seq,
            }),
        },
        &SystemClock,
    )
    .expect("the verdict appends");
    fixture
}

#[tokio::test]
async fn a_ready_task_on_a_protected_path_waits_for_the_person_under_checks() {
    let fixture = passed(with_a_task_branch_also_changing(&["AGENTS.md"]))
        .settings("[tasks]\nmerge = \"checks\"\n");
    let state = fixture.send(Method::GET, "/api/state", None).await;
    let task = task_in(&state, "T1");
    assert_eq!(task["derived"]["status"], json!("ready"), "{task}");
    assert_eq!(task["derived"]["for_you"], json!(true), "{task}");
    assert_eq!(task["awaits_accept"], json!(true), "{task}");
    // And the Accept it offers lands: the approval is recorded.
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
}

/// SHP-35's case: passed review, AGENTS.md (protected) declared in its scope,
/// `merge = checks`, no approval. The land step holds it for the person, so the
/// board says For you with an Accept; an approval of its head releases it, and
/// then (and only then) the board reads Merging.
#[tokio::test]
async fn a_ready_task_the_land_step_holds_is_for_you_until_approved_then_merging() {
    let fixture = with_a_declared_branch_for("T1", &["AGENTS.md"], &["AGENTS.md"]);
    let head = git_out(fixture.repo.path(), &["rev-parse", "shprd/r1/T1"]);
    let fixture = passed(fixture).settings("[tasks]\nmerge = \"checks\"\n");
    let state = fixture.send(Method::GET, "/api/state", None).await;
    let task = task_in(&state, "T1");
    assert_eq!(task["derived"]["status"], json!("ready"), "{task}");
    assert_eq!(task["derived"]["for_you"], json!(true), "{task}");
    assert_eq!(task["awaits_accept"], json!(true), "{task}");
    // The Accept the board offers is taken, not refused as "lands on its own":
    // the accept action and the land hold agree.
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    // The approval event the Accept records for this head.
    append(
        &fixture,
        EventKind::TaskApproved {
            task: "T1".to_string(),
            number: 0,
            head_sha: head,
        },
    );
    let state = fixture.send(Method::GET, "/api/state", None).await;
    let task = task_in(&state, "T1");
    assert_eq!(task["derived"]["status"], json!("merging"), "{task}");
    assert_eq!(task["derived"]["for_you"], json!(false), "{task}");
    assert_eq!(task["awaits_accept"], json!(false), "{task}");
}

#[tokio::test]
async fn a_ready_task_that_lands_by_itself_is_not_for_you() {
    for policy in ["checks", "auto"] {
        let fixture =
            passed(with_a_task_branch()).settings(&format!("[tasks]\nmerge = \"{policy}\"\n"));
        let state = fixture.send(Method::GET, "/api/state", None).await;
        let task = task_in(&state, "T1");
        assert_eq!(
            task["derived"]["status"],
            json!("merging"),
            "{policy}: {task}"
        );
        assert_eq!(task["derived"]["for_you"], json!(false), "{policy}: {task}");
        assert_eq!(task["awaits_accept"], json!(false), "{policy}: {task}");
    }
}

#[tokio::test]
async fn a_ready_task_waits_for_the_person_where_the_policy_asks() {
    let fixture = passed(with_a_task_branch()).settings("[tasks]\nmerge = \"ask\"\n");
    let state = fixture.send(Method::GET, "/api/state", None).await;
    let task = task_in(&state, "T1");
    assert_eq!(task["derived"]["for_you"], json!(true), "{task}");
    assert_eq!(task["awaits_accept"], json!(true), "{task}");
}

#[tokio::test]
async fn accepting_is_allowed_where_the_policy_asks() {
    let fixture = passed(with_a_task_branch()).settings("[tasks]\nmerge = \"ask\"\n");
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
}

#[tokio::test]
async fn accepting_is_refused_where_the_task_lands_by_itself() {
    for policy in ["checks", "auto"] {
        let fixture =
            passed(with_a_task_branch()).settings(&format!("[tasks]\nmerge = \"{policy}\"\n"));
        let reply = fixture
            .act(json!({"kind": "task.accept", "task": "T1"}))
            .await;
        assert_eq!(
            reply.status,
            StatusCode::CONFLICT,
            "{policy}: {:?}",
            reply.body
        );
    }
}

/// A protected branch asks whatever `tasks.merge` says: the board offers the
/// Accept and the Accept is taken, so the two agree.
#[tokio::test]
async fn accept_is_taken_where_a_protected_branch_asks_under_checks() {
    let fixture = passed(with_a_task_branch()).settings("[tasks]\nmerge = \"checks\"\n");
    std::fs::create_dir_all(fixture.repo.path().join(".shprd")).expect("dir");
    std::fs::write(
        fixture.repo.path().join(".shprd").join("config.toml"),
        "[land]\nprotected = [\"integration/m10\"]\n",
    )
    .expect("config");
    let state = fixture.send(Method::GET, "/api/state", None).await;
    let task = task_in(&state, "T1");
    assert_eq!(task["awaits_accept"], json!(true), "{task}");
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
}

// -- what the board reads back ---------------------------------------------

#[tokio::test]
async fn a_tasks_pull_request_reaches_the_board() {
    let fixture = with_a_task_branch();
    append(
        &fixture,
        EventKind::TaskPrOpened {
            task: "T1".to_string(),
            number: 42,
            url: "https://example.invalid/pr/42".to_string(),
            head: "shprd/r1/T1".to_string(),
        },
    );
    let state = fixture.send(Method::GET, "/api/state", None).await;
    assert_eq!(state.status, StatusCode::OK);
    let task = state.json()["tasks"]
        .as_array()
        .expect("the tasks")
        .iter()
        .find(|task| task["id"] == json!("T1"))
        .expect("T1's row");
    let pr = &task["pr"];
    assert_eq!(pr["number"], json!(42));
    assert_eq!(pr["state"], json!("open"));
    assert_eq!(pr["url"], json!("https://example.invalid/pr/42"));
    assert_eq!(pr["approved"], json!(false));
}

#[tokio::test]
async fn a_disclosed_decision_is_listed_for_the_card_and_answered_once_as_an_event() {
    // Item 18: a choice the worker disclosed is a decision to confirm, kept apart from
    // the findings; the person answers each as an event and the first answer stands.
    let fixture = with_a_working_task();
    let (engine, _, _) = recording_engine(Ok("x"));
    let engine = engine.with_report_reader(Arc::new(|_repo: &Path, _task: &str, attempt: u32| {
        (attempt == 1).then(|| shprd_core::review::ReviewReport {
            findings: vec![],
            decisions: vec![shprd_core::review::Decision {
                title: "Titan card stays dark".to_string(),
                detail: "disclosed in the summary".to_string(),
            }],
        })
    }));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let before = fixture
        .send(Method::GET, "/api/tasks/T1/decisions?attempt=1", None)
        .await;
    assert_eq!(before.status, StatusCode::OK, "{:?}", before.body);
    assert_eq!(
        before.json()["decisions"][0]["title"],
        "Titan card stays dark"
    );
    assert!(before.json()["decisions"][0].get("answer").is_none());

    let answer = json!({"attempt": 1, "of": "decision", "index": 1, "answer": "follow_up"});
    let sent = fixture
        .send(
            Method::POST,
            "/api/tasks/T1/remarks/answer",
            Some(answer.clone()),
        )
        .await;
    assert_eq!(sent.status, StatusCode::OK, "{:?}", sent.body);
    let after = fixture
        .send(Method::GET, "/api/tasks/T1/decisions?attempt=1", None)
        .await;
    assert_eq!(after.json()["decisions"][0]["answer"], "follow_up");
    let recorded = fixture
        .events()
        .into_iter()
        .filter(|event| {
            matches!(&event.kind, EventKind::AskAnswered { ask, answer, .. }
                if ask == "remark-1-d1" && answer == "follow-up task")
        })
        .count();
    assert_eq!(recorded, 1, "the answer is in the log");

    let again = fixture
        .send(Method::POST, "/api/tasks/T1/remarks/answer", Some(answer))
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT, "{:?}", again.body);
    let unknown = fixture
        .send(
            Method::POST,
            "/api/tasks/T1/remarks/answer",
            Some(json!({"attempt": 1, "of": "finding", "index": 1, "answer": "fix_it"})),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::CONFLICT, "{:?}", unknown.body);
}

#[tokio::test]
async fn override_readmit_and_sync_actions_run_the_rules_and_say_why_they_refuse() {
    // The board's Override, Readmit and Sync buttons: each is the verb's own rules.
    let fixture = with_a_working_task();
    // No failed gate on T1, or no reason: the override is refused with words.
    let reply = fixture
        .act(json!({"kind": "task.override", "task": "T1", "reason": ""}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
    // An agent nothing marked dry cannot be readmitted.
    let reply = fixture
        .act(json!({"kind": "agent.readmit", "agent": "pi", "reason": "quota is back"}))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
    // A service without a binary cannot sync, and says so.
    let reply = fixture.act(json!({"kind": "run.sync"})).await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
    assert!(
        reply.json().to_string().contains("sync"),
        "the reason names the verb: {:?}",
        reply.body
    );
}

#[tokio::test]
async fn pause_and_resume_actions_are_the_persons_and_show_on_the_board() {
    let fixture = with_a_working_task();
    let board = fixture.send(Method::GET, "/api/state", None).await;
    assert_eq!(board.json()["paused"], json!(false));
    // Nothing to resume while running.
    let reply = fixture.act(json!({"kind": "run.resume"})).await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);

    let reply = fixture.act(json!({"kind": "run.pause"})).await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    let board = fixture.send(Method::GET, "/api/state", None).await;
    assert_eq!(board.json()["paused"], json!(true));
    let paused = fixture
        .events()
        .into_iter()
        .rfind(|event| matches!(event.kind, shprd_core::event::EventKind::RunPaused))
        .expect("the pause is in the log");
    assert_eq!(paused.actor, shprd_core::event::Actor::Human);
    // A second pause changes nothing and says so.
    let reply = fixture.act(json!({"kind": "run.pause"})).await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);

    let reply = fixture.act(json!({"kind": "run.resume"})).await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    let board = fixture.send(Method::GET, "/api/state", None).await;
    assert_eq!(board.json()["paused"], json!(false));
}

#[tokio::test]
async fn a_hyphenated_id_survives_spawn_and_land() {
    let fixture = with_a_branch_for("SHP-12", &[]);
    let (engine, started, _) = recording_engine(Ok("started the worker"));
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    let start = fixture
        .act(json!({"kind": "task.start", "task": "SHP-12"}))
        .await;
    assert_eq!(start.status, StatusCode::OK, "{:?}", start.body);
    assert_eq!(start.json()["task"]["id"], json!("SHP-12"));
    assert_eq!(calls(&started)[0].1, "SHP-12");

    let fixture = passed_id(fixture, "SHP-12");
    let accept = fixture
        .act(json!({"kind": "task.accept", "task": "SHP-12"}))
        .await;
    assert_eq!(accept.status, StatusCode::OK, "{:?}", accept.body);
    let approved = fixture.events().into_iter().any(
        |event| matches!(&event.kind, EventKind::TaskApproved { task, .. } if task == "SHP-12"),
    );
    assert!(approved, "the landing names SHP-12");
}

#[tokio::test]
async fn accept_and_override_over_the_token_still_need_the_web_password() {
    let fixture = Fixture::new();
    for body in [
        json!({"kind": "task.accept", "task": "T9"}),
        json!({"kind": "task.override", "task": "T9", "reason": "r"}),
    ] {
        let bare = fixture.act_with(body.clone(), &[]).await;
        assert_eq!(bare.status, StatusCode::UNAUTHORIZED, "{body}");
        assert_eq!(bare.json()["code"], "reauth");
        let wrong = fixture
            .act_with(body.clone(), &[("x-shprd-password", "not it".to_string())])
            .await;
        assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    }
    // The right password passes the second factor: the engine answers instead.
    let right = fixture
        .act_with(
            json!({"kind": "task.accept", "task": "T9"}),
            &[("x-shprd-password", "shprd test password".to_string())],
        )
        .await;
    assert_eq!(right.status, StatusCode::NOT_FOUND, "{:?}", right.body);
    // With no password set the bearer alone is refused, whatever it sends.
    shprd_remote::PasswordStore::new(fixture._state.path())
        .clear()
        .expect("clears");
    let none = fixture
        .act_with(
            json!({"kind": "task.accept", "task": "T9"}),
            &[("x-shprd-password", "shprd test password".to_string())],
        )
        .await;
    assert_eq!(none.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_password_route_sets_changes_and_clears_without_echoing_it() {
    let fixture = Fixture::new();
    let store = shprd_remote::PasswordStore::new(fixture._state.path());
    store.clear().expect("clears");
    let key_file = shprd_remote::user_key_file(fixture.home.path());
    let read_key = || {
        fs::read_to_string(&key_file)
            .map(|k| k.trim().to_string())
            .ok()
    };
    let state = fixture
        .act_with_path("/api/password", json!({}), "GET")
        .await;
    assert_eq!(state.json()["set"], false);
    assert_eq!(state.json()["key"], false);
    // First set needs no current password; the answer never carries it or the key.
    let set = fixture
        .act_with_path(
            "/api/password",
            json!({"password": "first long passphrase"}),
            "POST",
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{:?}", set.body);
    assert!(!format!("{:?}", set.body).contains("passphrase"));
    // The set writes the user key in the person's shprd config, 0600, and Accept takes it.
    let first_key = read_key().expect("the set writes the user key");
    assert_eq!(first_key.len(), 64);
    assert!(
        !format!("{:?}", set.body).contains(&first_key),
        "never in an answer"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&key_file).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert!(
        !fixture.repo.path().join(".config").exists(),
        "never under the repository"
    );
    let state = fixture
        .act_with_path("/api/password", json!({}), "GET")
        .await;
    assert_eq!(state.json()["key"], true);
    assert!(!format!("{:?}", state.body).contains(&first_key));
    let accept = json!({"kind": "task.accept", "task": "T9"});
    let with_first = fixture
        .act_with(accept.clone(), &[("x-shprd-user-key", first_key.clone())])
        .await;
    assert_eq!(
        with_first.status,
        StatusCode::NOT_FOUND,
        "{:?}",
        with_first.body
    );
    // A change without, or with a wrong, current password is refused and changes nothing.
    for current in [None, Some("wrong one")] {
        let mut body = json!({"password": "second long passphrase"});
        if let Some(current) = current {
            body["current"] = json!(current);
        }
        let refused = fixture.act_with_path("/api/password", body, "POST").await;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{:?}", refused.body);
        assert!(!format!("{:?}", refused.body).contains("passphrase"));
    }
    assert_eq!(read_key().as_deref(), Some(first_key.as_str()));
    assert!(
        store
            .verify_blocking("first long passphrase")
            .expect("verify")
    );
    // A new password the rules refuse (too short) with the right current one is
    // refused and leaves the key file in place (MD13).
    let too_short = fixture
        .act_with_path(
            "/api/password",
            json!({"password": "short", "current": "first long passphrase"}),
            "POST",
        )
        .await;
    assert_eq!(
        too_short.status,
        StatusCode::BAD_REQUEST,
        "{:?}",
        too_short.body
    );
    assert_eq!(
        read_key().as_deref(),
        Some(first_key.as_str()),
        "a refused new password keeps the key"
    );
    // With the current one it changes, and the key is replaced.
    let changed = fixture
        .act_with_path(
            "/api/password",
            json!({"password": "second long passphrase", "current": "first long passphrase"}),
            "POST",
        )
        .await;
    assert_eq!(changed.status, StatusCode::OK, "{:?}", changed.body);
    assert!(
        store
            .verify_blocking("second long passphrase")
            .expect("verify")
    );
    let second_key = read_key().expect("a new key");
    assert_ne!(second_key, first_key);
    let old_one = fixture
        .act_with(accept.clone(), &[("x-shprd-user-key", first_key.clone())])
        .await;
    assert_eq!(old_one.status, StatusCode::UNAUTHORIZED);
    let new_one = fixture
        .act_with(accept.clone(), &[("x-shprd-user-key", second_key.clone())])
        .await;
    assert_eq!(new_one.status, StatusCode::NOT_FOUND, "{:?}", new_one.body);
    // Clearing needs the current one too, and removes the key.
    let no_clear = fixture
        .act_with_path("/api/password", json!({"clear": true}), "POST")
        .await;
    assert_eq!(no_clear.status, StatusCode::CONFLICT, "{:?}", no_clear.body);
    let cleared = fixture
        .act_with_path(
            "/api/password",
            json!({"clear": true, "current": "second long passphrase"}),
            "POST",
        )
        .await;
    assert_eq!(cleared.status, StatusCode::OK);
    assert!(!store.is_set().expect("is_set"));
    assert!(read_key().is_none(), "a clear removes the key");
    let after_clear = fixture
        .act_with(accept.clone(), &[("x-shprd-user-key", second_key)])
        .await;
    assert_eq!(after_clear.status, StatusCode::UNAUTHORIZED);
    // Each set, change and clear is told on the board, and no notice carries a password.
    let notices: Vec<String> = fixture
        .events()
        .into_iter()
        .filter_map(|event| match event.kind {
            shprd_core::event::EventKind::Escalated {
                task: None, body, ..
            } if body.contains("login password") => Some(body),
            _ => None,
        })
        .collect();
    assert_eq!(notices.len(), 3, "{notices:?}");
    for (notice, what) in notices
        .iter()
        .zip(["was set", "was changed", "was cleared"])
    {
        assert!(notice.contains(what), "{notice}");
        assert!(!notice.contains("passphrase"), "{notice}");
    }
}

#[tokio::test]
async fn a_blank_password_is_refused_with_a_400_and_nothing_is_stored() {
    let fixture = Fixture::new();
    let store = shprd_remote::PasswordStore::new(fixture._state.path());
    store.clear().expect("clears");
    for blank in ["", "   ", "\t\n  \t  \n  "] {
        let reply = fixture
            .act_with_path("/api/password", json!({"password": blank}), "POST")
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{blank:?}");
    }
    assert!(!store.is_set().expect("is_set"));
}

#[tokio::test]
async fn the_user_key_lands_a_task_and_without_it_the_token_never_does() {
    let fixture = Fixture::new();
    let key_file = shprd_remote::user_key_file(fixture.home.path());
    let accept = json!({"kind": "task.accept", "task": "T9"});
    // No key, or a made-up one: refused as the token alone (S34).
    for key in ["", "made up"] {
        let refused = fixture
            .act_with(accept.clone(), &[("x-shprd-user-key", key.to_string())])
            .await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{key:?}");
        assert_eq!(refused.json()["code"], "reauth");
    }
    // Entering the password once (a password set with the CLI, no key yet): a wrong or
    // empty one writes nothing and says no more than that.
    for wrong in ["", "not it"] {
        let reply = fixture
            .act_with_path("/api/password/unlock", json!({"password": wrong}), "POST")
            .await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{wrong:?}");
        assert!(!key_file.exists());
    }
    let unlocked = fixture
        .act_with_path(
            "/api/password/unlock",
            json!({"password": "shprd test password"}),
            "POST",
        )
        .await;
    assert_eq!(unlocked.status, StatusCode::OK, "{:?}", unlocked.body);
    let key = fs::read_to_string(&key_file)
        .expect("the key is written")
        .trim()
        .to_string();
    assert!(
        !format!("{:?}", unlocked.body).contains(&key),
        "never in an answer"
    );
    // Entering it again keeps the same key (the desktop already reads it).
    fixture
        .act_with_path(
            "/api/password/unlock",
            json!({"password": "shprd test password"}),
            "POST",
        )
        .await;
    assert_eq!(
        fs::read_to_string(&key_file).expect("still there").trim(),
        key
    );
    // Accept and Override now pass the second factor with the key alone.
    for body in [
        accept.clone(),
        json!({"kind": "task.override", "task": "T9", "reason": "r"}),
    ] {
        let reply = fixture
            .act_with(body.clone(), &[("x-shprd-user-key", key.clone())])
            .await;
        // Past the second factor: the engine answers that T9 is not on the board.
        assert_ne!(reply.status, StatusCode::UNAUTHORIZED, "{body}");
        assert!(
            format!("{:?}", reply.body).contains("does not exist")
                || reply.status == StatusCode::NOT_FOUND,
            "{body}: {:?}",
            reply.body
        );
    }
    // With no password set the key stands for nothing.
    shprd_remote::PasswordStore::new(fixture._state.path())
        .clear()
        .expect("clears");
    let none = fixture.act_with(accept, &[("x-shprd-user-key", key)]).await;
    assert_eq!(none.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_desktop_key_accepts_and_overrides_with_no_password_but_nothing_else() {
    let fixture = Fixture::new();
    // No login password at all: the desktop window still works, the web does not.
    shprd_remote::PasswordStore::new(fixture._state.path())
        .clear()
        .expect("clears");
    let key = fs::read_to_string(shprd_remote::desktop_key_file(fixture.home.path()))
        .expect("the service wrote the desktop key")
        .trim()
        .to_string();
    for body in [
        json!({"kind": "task.accept", "task": "T9"}),
        json!({"kind": "task.override", "task": "T9", "reason": "r"}),
    ] {
        // The bearer token alone, or a made-up desktop key, is still refused.
        for given in ["", "made up"] {
            let refused = fixture
                .act_with(body.clone(), &[("x-shprd-desktop-key", given.to_string())])
                .await;
            assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{body} {given:?}");
            assert_eq!(refused.json()["code"], "reauth");
        }
        // The desktop key passes the second factor (the engine then says T9 is unknown).
        let reply = fixture
            .act_with(body.clone(), &[("x-shprd-desktop-key", key.clone())])
            .await;
        assert_ne!(
            reply.status,
            StatusCode::UNAUTHORIZED,
            "{body}: {:?}",
            reply.body
        );
    }
    // It stands for Accept and Override only: starting a run still needs the password.
    let run = fixture
        .act_with(
            json!({"kind": "run.start", "run_id": "r1"}),
            &[("x-shprd-desktop-key", key)],
        )
        .await;
    assert_eq!(run.status, StatusCode::UNAUTHORIZED, "{:?}", run.body);
}

/// Fails task `T1`'s review at its branch's tip with a round left for nobody:
/// the spent-rounds card (`review-out-1`) is open, as the engine raises it.
fn review_spent(fixture: Fixture) -> Fixture {
    use shprd_core::event::{Finding, ReviewSource, Severity};
    git(fixture.repo.path(), &["checkout", "-q", "shprd/r1/T1"]);
    let head = git_out(fixture.repo.path(), &["rev-parse", "shprd/r1/T1"]);
    let path = fixture.repo.path().join(".shprd").join("events.jsonl");
    let mut log = EventLog::open(&path).expect("the log opens");
    let request = log
        .append(
            Actor::Engine,
            EventKind::ReviewRequested {
                task: "T1".to_string(),
                attempt: 1,
                reviewer: "codex".to_string(),
                degraded: false,
                note: None,
                head: Some(head),
            },
            &SystemClock,
        )
        .expect("the request appends");
    log.append(
        Actor::Engine,
        EventKind::GateFailed {
            task: "T1".to_string(),
            attempt: 1,
            gate: shprd_core::gate::REVIEW_GATE.to_string(),
            findings: vec![Finding {
                severity: Severity::Major,
                title: "shprd test finding".to_string(),
                location: Some("kept.txt:2".to_string()),
                detail: String::new(),
            }],
            source: Some(ReviewSource {
                reviewer: "codex".to_string(),
                findings_sha256: "0".repeat(64),
                request_seq: request.seq,
            }),
        },
        &SystemClock,
    )
    .expect("the verdict appends");
    let ask = shprd_core::gate::rounds_spent_ask(1);
    let body = "T1: its review of attempt 1 failed 1 time(s) and no round is left".to_string();
    let options: Vec<String> = shprd_core::gate::ROUNDS_SPENT_OPTIONS
        .iter()
        .map(|choice| (*choice).to_string())
        .collect();
    log.append(
        Actor::Engine,
        EventKind::AskRaised {
            task: "T1".to_string(),
            ask: ask.clone(),
            ask_kind: shprd_core::ask::AskKind::Question,
            text: body.clone(),
            options: options.clone(),
            created_at_ms: 1,
            expires_at_ms: None,
        },
        &SystemClock,
    )
    .expect("the card is raised");
    shprd_core::ask::AskQueue::for_repo(fixture.repo.path())
        .raise(
            &shprd_core::ask::Ask::new(ask, "T1", shprd_core::ask::AskKind::Question, body, 1)
                .with_options(options),
        )
        .expect("the ask file");
    fixture
}

/// SHP-50: a task that spent its review rounds offers Accept anyway on its row,
/// listing what is left; one press records the override and the approval.
#[tokio::test]
async fn accept_anyway_lands_a_task_whose_review_rounds_are_spent_in_one_step() {
    let fixture = review_spent(with_a_task_branch());
    let state = fixture.send(Method::GET, "/api/state", None).await;
    let task = task_in(&state, "T1");
    assert_eq!(task["accept_anyway"], json!(true), "{task}");
    assert_eq!(
        task["spent_findings"],
        json!(["major: shprd test finding (kept.txt:2)"]),
        "{task}"
    );
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    let events = fixture.events();
    assert!(
        events.iter().any(|event| matches!(
            &event.kind,
            EventKind::Override { task, rule, .. }
                if task == "T1" && rule == shprd_core::rules::INTEGRATE_AFTER_FAILED_GATE
        )),
        "the override is recorded"
    );
    let tip = git_out(fixture.repo.path(), &["rev-parse", "shprd/r1/T1"]);
    assert!(
        events.iter().any(|event| matches!(
            &event.kind,
            EventKind::TaskApproved { task, head_sha, .. } if task == "T1" && *head_sha == tip
        )),
        "the approval names the reviewed tip"
    );
    // Nothing is left to press: the card is answered and the row offers no more.
    let after = task_in(&fixture.send(Method::GET, "/api/state", None).await, "T1");
    assert_eq!(after["accept_anyway"], json!(false), "{after}");
}

/// SHP-50: Accept on a passed task is one press; it records an approval and no override.
#[tokio::test]
async fn accept_on_a_passed_task_is_one_press_with_no_override() {
    let fixture = passed(with_a_task_branch());
    let state = fixture.send(Method::GET, "/api/state", None).await;
    let task = task_in(&state, "T1");
    assert_eq!(task["accept_anyway"], json!(false), "{task}");
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    let events = fixture.events();
    assert!(
        events.iter().any(
            |event| matches!(&event.kind, EventKind::TaskApproved { task, .. } if task == "T1")
        )
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(&event.kind, EventKind::Override { .. })),
        "a passed task needs no override"
    );
}

/// SHP-50: where the engine lands by itself (`checks`), Accept anyway still
/// records the override in the one press, and the engine lands the task.
#[tokio::test]
async fn accept_anyway_under_checks_records_the_override_and_leaves_the_landing_to_the_engine() {
    let fixture = review_spent(with_a_task_branch()).settings("[tasks]\nmerge = \"checks\"\n");
    let reply = fixture
        .act(json!({"kind": "task.accept", "task": "T1"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    let events = fixture.events();
    assert!(
        events
            .iter()
            .any(|event| matches!(&event.kind, EventKind::Override { task, .. } if task == "T1"))
    );
}

// -- run.start: the board's Start run -----------------------------------------

/// A service with no run, whose binary-side verb records the line it was given.
fn a_board_with_no_run(target: &str) -> (Fixture, Calls) {
    let fixture = Fixture::prepared(TempDir::new().expect("repo dir")).settings(&format!(
        "version = 1\n\n[tasks]\nrelease_target = \"{target}\"\n"
    ));
    let seen: Calls = Arc::default();
    let recorder = Arc::clone(&seen);
    let run: shprd_server::RunVerb = Arc::new(move |repo: &Path, verb: &str| {
        recorder
            .lock()
            .expect("the lock")
            .push((repo.display().to_string(), verb.to_string()));
        Ok(())
    });
    let engine = Engine::new(Arc::new(|_, _| Ok(String::new()))).with_run_verb(run);
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    (fixture, seen)
}

#[tokio::test]
async fn start_run_cuts_the_integration_branch_from_the_release_target_through_the_persons_verb() {
    let (fixture, seen) = a_board_with_no_run("release/2099");
    let reply = fixture
        .act(json!({"kind": "run.start", "run_id": "r2099"}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert_eq!(
        calls(&seen),
        vec![(
            fixture.repo.path().display().to_string(),
            "run start --run-id r2099 --base integration/r2099 --integration integration/r2099 \
             --from release/2099"
                .to_string()
        )],
        "the click runs the person's own `run start`, base and integration one branch"
    );
}

#[tokio::test]
async fn start_run_proposes_an_id_and_refuses_an_unsafe_one_and_an_open_run() {
    let (fixture, seen) = a_board_with_no_run("main");
    let bad = fixture
        .act(json!({"kind": "run.start", "run_id": "r1 --yes"}))
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{:?}", bad.body);
    assert!(calls(&seen).is_empty(), "nothing ran for a bad id");

    let reply = fixture.act(json!({"kind": "run.start"})).await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    let line = &calls(&seen)[0].1;
    assert!(line.starts_with("run start --run-id r"), "{line}");

    // With a run open, a second start is refused with its reason.
    let open = Fixture::new();
    let reply = open.act(json!({"kind": "run.start"})).await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
    assert!(reply.json().to_string().contains("already open"));
}

#[tokio::test]
async fn start_run_refuses_a_release_target_git_would_reject_before_any_verb_runs() {
    for target in [
        "-x", ".hidden", "a b", "a..b", "a~1", "a:b", "a?", "a*", "a[b", "a\\\\b", "a@{b", "a//b",
        "a/", "a.", "a.lock", "a/.b", "@",
    ] {
        let (fixture, seen) = a_board_with_no_run(target);
        let reply = fixture
            .act(json!({"kind": "run.start", "run_id": "r2099"}))
            .await;
        assert_eq!(
            reply.status,
            StatusCode::CONFLICT,
            "{target}: {:?}",
            reply.body
        );
        assert!(
            reply.json().to_string().contains("release target"),
            "{target}: {:?}",
            reply.body
        );
        assert!(calls(&seen).is_empty(), "{target}: nothing ran");
    }
}

#[tokio::test]
async fn an_agent_cannot_start_a_run_over_the_token() {
    let (fixture, seen) = a_board_with_no_run("main");
    // The token alone, without the person's password, is what an agent holds.
    let reply = fixture.act_with(json!({"kind": "run.start"}), &[]).await;
    assert_ne!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert!(calls(&seen).is_empty(), "no run was started");
}

// -- run.close and run.end: the board's ends of a run ---------------------------

#[tokio::test]
async fn an_agent_cannot_close_or_end_a_run_over_the_token() {
    let (fixture, seen) = a_run_with_one_unfinished_task();
    // The token alone, without the person's password, is what an agent holds.
    for body in [
        json!({"kind": "run.close"}),
        json!({"kind": "run.end", "tasks": ["T1"]}),
    ] {
        let reply = fixture.act_with(body, &[]).await;
        assert_ne!(reply.status, StatusCode::OK, "{:?}", reply.body);
    }
    assert!(calls(&seen).is_empty(), "no verb ran for the bare token");
}

/// A service whose run has one queued task `T1`, and whose binary-side verb
/// records the line it was given.
fn a_run_with_one_unfinished_task() -> (Fixture, Calls) {
    let fixture = with_a_working_task();
    let seen: Calls = Arc::default();
    let recorder = Arc::clone(&seen);
    let run: shprd_server::RunVerb = Arc::new(move |repo: &Path, verb: &str| {
        recorder
            .lock()
            .expect("the lock")
            .push((repo.display().to_string(), verb.to_string()));
        Ok(())
    });
    let engine = Engine::new(Arc::new(|_, _| Ok(String::new()))).with_run_verb(run);
    let fixture = Fixture {
        app: fixture.app.with_engine(engine),
        ..fixture
    };
    (fixture, seen)
}

#[tokio::test]
async fn the_board_offers_end_run_naming_the_tasks_it_leaves_and_not_close() {
    let (fixture, _) = a_run_with_one_unfinished_task();
    let board = fixture.send(Method::GET, "/api/state", None).await;
    let end = &board.json()["run_end"];
    assert_eq!(end["can_close"], json!(false), "{end}");
    let leaves = end["leaves"].as_array().expect("the leaves");
    assert_eq!(leaves.len(), 1, "{end}");
    assert_eq!(leaves[0]["task"], json!("T1"));
    assert_eq!(leaves[0]["status"], json!("working"));
    assert!(
        leaves[0]["branch"].is_string(),
        "its branch is named: {end}"
    );
}

#[tokio::test]
async fn end_run_runs_the_persons_verb_only_when_the_confirm_names_what_is_left() {
    let (fixture, seen) = a_run_with_one_unfinished_task();
    // A confirm that names something else, or nothing, ends nothing.
    for tasks in [json!([]), json!(["T9"]), json!(["T1", "T9"])] {
        let reply = fixture
            .act(json!({"kind": "run.end", "tasks": tasks}))
            .await;
        assert_eq!(reply.status, StatusCode::CONFLICT, "{:?}", reply.body);
        assert!(reply.message().contains("changed"), "{}", reply.message());
    }
    assert!(calls(&seen).is_empty(), "no verb ran for a stale confirm");

    let reply = fixture
        .act(json!({"kind": "run.end", "tasks": ["T1"]}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert_eq!(
        calls(&seen),
        vec![(
            fixture.repo.path().display().to_string(),
            "run end --confirmed".to_string()
        )],
        "the board's confirm replaces the terminal prompt, as the person's verb"
    );
}

#[tokio::test]
async fn close_run_runs_the_persons_close() {
    let (fixture, seen) = a_run_with_one_unfinished_task();
    assert!(calls(&seen).is_empty(), "nothing ran yet");

    let reply = fixture.act(json!({"kind": "run.close"})).await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
    assert_eq!(
        calls(&seen),
        vec![(
            fixture.repo.path().display().to_string(),
            "run close".to_string()
        )]
    );
}

#[tokio::test]
async fn the_board_offers_close_run_with_its_reason_once_every_task_landed_through_its_own_pr() {
    let repo = TempDir::new().expect("repo dir");
    start_run(repo.path());
    let fixture = Fixture::prepared(repo);
    append(
        &fixture,
        EventKind::TaskAdded {
            task: "T1".to_string(),
            title: "a landed task".to_string(),
            scope: vec!["kept.txt".to_string()],
            acceptance: vec!["it works".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        },
    );
    append(
        &fixture,
        EventKind::TaskPrOpened {
            task: "T1".to_string(),
            number: 5,
            url: "https://example.invalid/pr/5".to_string(),
            head: "shprd/r1/T1".to_string(),
        },
    );
    append(
        &fixture,
        EventKind::TaskLanded {
            task: "T1".to_string(),
            base: "main".to_string(),
            head: "abc1234".to_string(),
            number: Some(5),
            outcome: shprd_core::event::LandOutcome::Merged,
        },
    );
    let board = fixture.send(Method::GET, "/api/state", None).await;
    let end = &board.json()["run_end"];
    assert_eq!(end["can_close"], json!(true), "{end}");
    assert_eq!(end["leaves"], json!([]), "nothing to keep: {end}");
    let note = end["close_note"].as_str().expect("it says why it is safe");
    assert!(
        note.contains("main") && note.contains("integration/m10"),
        "{note}"
    );
}
