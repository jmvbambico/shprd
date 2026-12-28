//! The chat route's acceptance tests: cursor paging over a recorded session,
//! the space a page is read for, and a turn typed back into the agent.
//!
//! Nothing here needs a terminal, a model or a network. Each test writes its own
//! home — a settings file naming the coordinator's program and a recorded
//! session under it — so the service reads a transcript a test wrote and never
//! the developer's own. The send path is proved with a [`ChatWriter`] that
//! records what would have been typed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use shprd_agents::spec::TranscriptFormat;
use shprd_agents::transcript::cwd_slug;
use shprd_core::event::{Actor, EventKind};
use shprd_core::log::{EventLog, SystemClock};
use shprd_server::{AnswerStep, App, ChatWriter, TermKey};
use tempfile::TempDir;
use tower::ServiceExt;

/// The `Host` every fixture request is addressed to.
///
/// The gate refuses a request with no `Host` (`421`), so a test that drove the
/// router without one would be testing the refusal, not the route.
const HOST: &str = "127.0.0.1:18080";

/// The port the fixtures claim in their `Origin` and `service.json`.
const PORT: u16 = 18_082;

/// A chat writer that keeps every line it was asked to type.
#[derive(Debug, Default)]
struct Recorder {
    lines: Mutex<Vec<(Option<String>, String)>>,
    /// The steps each answer pressed, by space.
    answers: Mutex<Vec<(Option<String>, Vec<AnswerStep>)>>,
    /// The spaces an Escape was pressed in.
    stops: Mutex<Vec<Option<String>>>,
    refuse: bool,
    /// When the coordinator this writer types into started, if it says.
    started_ms: Option<u64>,
    /// Whether it says shprd's coordinator is running (`None`: it does not say).
    running: Option<bool>,
}

impl Recorder {
    /// What was typed, as `(space, text)`.
    fn lines(&self) -> Vec<(Option<String>, String)> {
        self.lines.lock().unwrap().clone()
    }
}

impl ChatWriter for Recorder {
    fn interrupt(&self, space: Option<&str>) -> Result<(), String> {
        self.stops.lock().unwrap().push(space.map(str::to_owned));
        Ok(())
    }

    fn coordinator_running(&self) -> Option<bool> {
        self.running
    }

    fn answer(&self, space: Option<&str>, steps: &[AnswerStep]) -> Result<(), String> {
        self.answers
            .lock()
            .unwrap()
            .push((space.map(str::to_owned), steps.to_vec()));
        Ok(())
    }

    fn started_ms(&self, space: Option<&str>) -> Option<u64> {
        space.is_none().then_some(self.started_ms).flatten()
    }

    fn send(&self, space: Option<&str>, text: &str) -> Result<(), String> {
        if self.refuse {
            return Err("no open pane for the coordinator".to_string());
        }
        self.lines
            .lock()
            .unwrap()
            .push((space.map(str::to_owned), text.to_owned()));
        Ok(())
    }
}

/// One prepared service, its temp directories and the writer it types through.
struct Fixture {
    app: App,
    token: String,
    repo: TempDir,
    home: TempDir,
    state: TempDir,
    recorder: Arc<Recorder>,
}

impl Fixture {
    /// A service whose coordinator runs `program`, with a run started.
    fn new(program: &str) -> Self {
        let repo = tempfile::tempdir().expect("repo dir");
        start_run(repo.path());
        let home = tempfile::tempdir().expect("home dir");
        write_settings(home.path(), program);
        Self::prepared(repo, home)
    }

    /// [`Fixture::new`]'s service, with a recorder it types through.
    fn prepared(repo: TempDir, home: TempDir) -> Self {
        Self::prepared_with(repo, home, Arc::new(Recorder::default()))
    }

    /// A service over `repo` and `home`, typing through `recorder`.
    fn prepared_with(repo: TempDir, home: TempDir, recorder: Arc<Recorder>) -> Self {
        let state = tempfile::tempdir().expect("state dir");
        let writer: Arc<dyn ChatWriter> = recorder.clone();
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let app = App::prepare(repo.path(), PORT, &Actor::Human, state.path(), None)
            .expect("prepare")
            .with_home(home.path().to_path_buf())
            // The agents' own records live under the home *they* ran with, which
            // in this fixture is the same temp home the settings live in: a
            // transcript a test wrote is found, and the developer's real
            // `~/.claude` is never read.
            .with_transcript_roots(shprd_agents::transcript::Roots::at(home.path()))
            .with_data(data)
            .with_prompts_dir(home.path().join(".config").join("shprd").join("prompts"))
            .with_chat_writer(writer);
        let token = std::fs::read_to_string(app.info().token_path)
            .expect("the token file")
            .trim()
            .to_string();
        Self {
            app,
            token,
            repo,
            home,
            state,
            recorder,
        }
    }

    /// The service reading a copy of the shipped data in which kilo has no
    /// `[transcript]` section: a program whose record shprd cannot read.
    fn with_kilo_unreadable(mut self) -> Self {
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).expect("a data copy");
            for entry in std::fs::read_dir(from).expect("the data dir").flatten() {
                let path = entry.path();
                let target = to.join(entry.file_name());
                if path.is_dir() {
                    copy(&path, &target);
                } else {
                    std::fs::copy(&path, &target).expect("a data file");
                }
            }
        }
        let data = self.home.path().join("data-copy");
        copy(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"),
            &data,
        );
        let kilo = data.join("harness").join("kilo.toml");
        let text = std::fs::read_to_string(&kilo).expect("kilo.toml");
        let start = text.find("[transcript]").expect("a transcript section");
        let end = start + text[start..].find("[quota]").expect("the section after it");
        std::fs::write(&kilo, format!("{}{}", &text[..start], &text[end..])).expect("write");
        self.app = self.app.with_data(data);
        self
    }

    /// The service with a host that refuses every write, as a space with no
    /// open pane does.
    fn with_a_refusing_host(mut self) -> Self {
        self.app = self.app.with_chat_writer(Arc::new(Recorder {
            refuse: true,
            ..Recorder::default()
        }));
        self
    }

    /// Where the coordinator's recorded session lives for this repository.
    fn coordinator_record(&self) -> PathBuf {
        let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, self.repo.path());
        self.home
            .path()
            .join(".claude")
            .join("projects")
            .join(slug)
            .join("s1.jsonl")
    }

    /// Writes a claude session with `messages` for the directory `cwd`'s slug.
    fn write_session(&self, cwd: &Path, name: &str, messages: &[(bool, &str)]) {
        // The session's folder is the slug the reader looks for, which is the
        // one for the resolved directory: this is the same rule, so a fixture
        // and a lookup cannot disagree about which folder a session is in.
        let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, cwd);
        let dir = self.home.path().join(".claude").join("projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let mut text = String::new();
        for (from_the_person, words) in messages {
            let role = if *from_the_person {
                "user"
            } else {
                "assistant"
            };
            let value = json!({
                "type": role,
                "isSidechain": false,
                "timestamp": "2026-11-04T10:00:00.000Z",
                "message": {"role": role, "content": words},
            });
            text.push_str(&value.to_string());
            text.push('\n');
        }
        std::fs::write(dir.join(name), text).unwrap();
    }

    /// Appends one raw JSONL line to the coordinator's record.
    fn append_line(&self, value: Value) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(self.coordinator_record())
            .unwrap();
        writeln!(file, "{value}").unwrap();
    }

    /// The coordinator's agent calls its question tool and waits.
    fn ask_question(&self, id: &str) {
        self.append_line(json!({
            "type": "assistant",
            "isSidechain": false,
            "message": {"role": "assistant", "content": [{
                "type": "tool_use", "id": id, "name": "AskUserQuestion",
                "input": {"questions": [{
                    "header": "Host",
                    "question": "Set the host to herdr-desktop?",
                    "multiSelect": false,
                    "options": [
                        {"label": "Yes", "description": "set it"},
                        {"label": "No", "description": "leave it"},
                    ],
                }]},
            }]},
        }));
    }

    /// The coordinator's agent calls its question tool with three questions: a
    /// pick-one, a pick-several (with an option preview) and a pick-one.
    fn ask_three(&self, id: &str) {
        self.append_line(json!({
            "type": "assistant",
            "isSidechain": false,
            "message": {"role": "assistant", "content": [{
                "type": "tool_use", "id": id, "name": "AskUserQuestion",
                "input": {"questions": [
                    {"header": "Host", "question": "Which host?", "multiSelect": false,
                     "options": [
                        {"label": "Fly", "description": "edge"},
                        {"label": "Render", "description": "simple"},
                     ]},
                    {"header": "Extras", "question": "Which extras?", "multiSelect": true,
                     "options": [
                        {"label": "Logs", "description": "tail them", "preview": "$ logs --tail\n  ok"},
                        {"label": "Metrics", "description": "graph them"},
                        {"label": "Alerts", "description": "page me"},
                     ]},
                    {"header": "Region", "question": "Which region?", "multiSelect": false,
                     "options": [
                        {"label": "eu", "description": "Europe"},
                        {"label": "us", "description": "America"},
                     ]},
                ]},
            }]},
        }));
    }

    /// Appends one message to the coordinator's record, as a CLI would.
    fn append(&self, from_the_person: bool, words: &str) {
        use std::io::Write;
        let role = if from_the_person { "user" } else { "assistant" };
        let value = json!({
            "type": role,
            "isSidechain": false,
            "message": {"role": role, "content": words},
        });
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(self.coordinator_record())
            .unwrap();
        writeln!(file, "{value}").unwrap();
    }

    /// Adds the task `id` and starts attempt 1 of it in `worktree`.
    fn spawn_task(&self, id: &str, agent: &str, worktree: &Path) {
        let log = self.repo.path().join(".shprd").join("events.jsonl");
        let mut log = EventLog::open(&log).expect("the log opens");
        log.append(
            Actor::Orchestrator,
            EventKind::TaskAdded {
                task: id.to_string(),
                title: format!("task {id}"),
                scope: vec!["crates/shprd-core".to_string()],
                acceptance: vec!["it works".to_string()],
                tags: Vec::new(),
                skills: Vec::new(),
                deps: Vec::new(),
            },
            &SystemClock,
        )
        .expect("the task is added");
        log.append(
            Actor::Engine,
            EventKind::Spawned {
                task: id.to_string(),
                attempt: 1,
                agent: agent.to_string(),
                model: None,
                worktree: worktree.display().to_string(),
                branch: format!("work/{id}"),
            },
            &SystemClock,
        )
        .expect("the attempt is spawned");
    }

    /// Sends one request through the router.
    async fn send(&self, call: Call) -> Reply {
        let response = self
            .app
            .router()
            .oneshot(call.request())
            .await
            .expect("the router answers");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("the body reads")
            .to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply { status, body }
    }

    /// `GET /api/chat` for `space`, from `since`.
    async fn chat(&self, space: &str, since: &str) -> Reply {
        self.send(
            Call::get(&format!("/api/chat?space={space}&since={since}")).with_token(&self.token),
        )
        .await
    }
}

/// One request being built.
struct Call {
    method: Method,
    uri: String,
    token: Option<String>,
    write_header: bool,
    body: Option<Value>,
}

impl Call {
    fn get(uri: &str) -> Self {
        Self {
            method: Method::GET,
            uri: uri.to_string(),
            token: None,
            write_header: false,
            body: None,
        }
    }

    fn post(uri: &str, body: Value) -> Self {
        Self {
            method: Method::POST,
            uri: uri.to_string(),
            token: None,
            write_header: false,
            body: Some(body),
        }
    }

    fn with_token(mut self, token: &str) -> Self {
        self.token = Some(token.to_string());
        self
    }

    fn with_write_header(mut self) -> Self {
        self.write_header = true;
        self
    }

    fn request(&self) -> Request<Body> {
        let mut builder = Request::builder()
            .method(self.method.clone())
            .uri(&self.uri)
            .header(header::HOST, HOST);
        if let Some(token) = &self.token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if self.write_header {
            builder = builder.header("x-shprd", "1");
        }
        let body = match &self.body {
            Some(value) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        builder.body(body).expect("the request builds")
    }
}

/// One answer.
struct Reply {
    status: StatusCode,
    body: Value,
}

impl Reply {
    fn note(&self) -> &str {
        self.body
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    fn messages(&self) -> &[Value] {
        self.body
            .get("messages")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn cursor(&self) -> String {
        self.body
            .get("cursor")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }
}

/// Starts a run, the log's first event every rule needs.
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

/// Writes the person's settings, naming `program` as the coordinator.
///
/// `roles.coordinator.agent` is the key the settings page and `shprd settings
/// set roles.coordinator.agent <program>` write, so it is the one a chat has to
/// read: a test that used another id would pass while a person's real file
/// failed.
fn write_settings(home: &Path, program: &str) {
    write_settings_toml(home, &format!("[roles.coordinator]\nagent = {program:?}\n"));
}

/// Writes `settings.toml` exactly as given.
fn write_settings_toml(home: &Path, text: &str) {
    let dir = home.join(".config").join("shprd");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("settings.toml"), text).unwrap();
}

#[tokio::test]
async fn a_coordinator_page_reads_the_agents_record() {
    let fixture = Fixture::new("claude");
    fixture.write_session(
        fixture.repo.path(),
        "s1.jsonl",
        &[
            (true, "What did the last pass do?"),
            (false, "It landed T1 and started T2."),
        ],
    );
    let reply = fixture.chat("coordinator", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["space"], "coordinator");
    assert_eq!(reply.body["program"], "claude");
    assert_eq!(reply.body["session"], "s1");
    assert_eq!(reply.body["more"], false);
    assert_eq!(reply.messages().len(), 2);
    assert_eq!(reply.messages()[0]["role"], "user");
    assert_eq!(reply.messages()[0]["text"], "What did the last pass do?");
    assert_eq!(reply.messages()[1]["role"], "assistant");
    assert!(reply.messages()[1]["at_ms"].is_i64());
}

#[tokio::test]
async fn a_cursor_pages_forward_and_a_repeated_cursor_sees_nothing_again() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "first")]);
    let first = fixture.chat("coordinator", "").await;
    assert_eq!(first.messages().len(), 1);
    fixture.append(false, "second");
    fixture.append(true, "third");
    let second = fixture.chat("coordinator", &first.cursor()).await;
    assert_eq!(second.messages().len(), 2, "{}", second.body);
    assert_eq!(second.messages()[1]["text"], "third");
    let again = fixture.chat("coordinator", &second.cursor()).await;
    assert!(again.messages().is_empty());
    assert_eq!(again.cursor(), second.cursor());
    assert_eq!(again.note(), "nothing new");
}

#[tokio::test]
async fn a_long_record_opens_at_the_newest_and_pages_back_to_the_start() {
    let fixture = Fixture::new("claude");
    let messages: Vec<(bool, String)> = (0..450).map(|n| (true, format!("message {n}"))).collect();
    let borrowed: Vec<(bool, &str)> = messages
        .iter()
        .map(|(who, text)| (*who, text.as_str()))
        .collect();
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &borrowed);
    let first = fixture.chat("coordinator", "").await;
    assert_eq!(first.messages().len(), 200);
    assert_eq!(first.body["more"], false);
    assert_eq!(first.messages()[0]["text"], "message 250");
    assert_eq!(first.messages()[199]["text"], "message 449");
    let mut older = first.body["older"].as_str().expect("older").to_owned();
    let mut texts: Vec<String> = Vec::new();
    let mut pages = Vec::new();
    loop {
        let page = fixture
            .send(
                Call::get(&format!(
                    "/api/chat?space=coordinator&since={}&before={older}",
                    first.cursor()
                ))
                .with_token(&fixture.token),
            )
            .await;
        // A backward page never moves the forward cursor.
        assert_eq!(page.cursor(), first.cursor());
        pages.push(
            page.messages()
                .iter()
                .map(|m| m["text"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>(),
        );
        match page.body["older"].as_str() {
            Some(next) => older = next.to_owned(),
            None => break,
        }
    }
    for page in pages.iter().rev() {
        texts.extend(page.iter().cloned());
    }
    assert_eq!(texts.len(), 250);
    assert_eq!(texts[0], "message 0");
    assert_eq!(texts[249], "message 249");
    // What is appended after the first read follows forward, once.
    fixture.append(false, "after");
    let next = fixture.chat("coordinator", &first.cursor()).await;
    assert_eq!(next.messages().len(), 1);
    assert_eq!(next.messages()[0]["text"], "after");
    // A reload that lost its cursor opens at the newest, not at the start.
    let reload = fixture.chat("coordinator", "").await;
    assert_eq!(reload.messages()[199]["text"], "after");
}

#[tokio::test]
async fn a_task_space_reads_its_workers_record_from_its_worktree() {
    let fixture = Fixture::new("pi");
    let worktree = fixture.home.path().join("worktrees").join("T1");
    std::fs::create_dir_all(&worktree).unwrap();
    fixture.spawn_task("T1", "claude", &worktree);
    fixture.write_session(&worktree, "worker.jsonl", &[(false, "T1 is done.")]);
    let reply = fixture.chat("T1", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["space"], "T1");
    assert_eq!(reply.body["program"], "claude");
    assert_eq!(reply.body["session"], "worker");
    assert_eq!(reply.messages()[0]["text"], "T1 is done.");
}

#[tokio::test]
async fn a_task_that_never_started_says_so_rather_than_answering_nothing() {
    let fixture = Fixture::new("claude");
    let log = fixture.repo.path().join(".shprd").join("events.jsonl");
    let mut log = EventLog::open(&log).expect("the log opens");
    log.append(
        Actor::Orchestrator,
        EventKind::TaskAdded {
            task: "T9".to_string(),
            title: "queued".to_string(),
            scope: vec!["crates/shprd-core".to_string()],
            acceptance: vec!["it works".to_string()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        },
        &SystemClock,
    )
    .expect("the task is added");
    let reply = fixture.chat("T9", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(reply.messages().is_empty());
    assert!(reply.note().contains("has not started"), "{}", reply.note());
}

#[tokio::test]
async fn a_task_nobody_added_is_a_typed_refusal() {
    let fixture = Fixture::new("claude");
    let reply = fixture.chat("T404", "").await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    assert_eq!(reply.body["code"], "unknown_task");
}

#[tokio::test]
async fn a_program_with_no_reader_says_so() {
    let fixture = Fixture::new("kilo").with_kilo_unreadable();
    let reply = fixture.chat("coordinator", "").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(
        reply.note().contains("cannot read kilo"),
        "{}",
        reply.note()
    );
}

#[tokio::test]
async fn the_harness_table_is_read_from_the_copy_the_binary_ships() {
    // An installed `shprd` has no data directory at all: the table comes from
    // the copy embedded at build time. The chat has to find a program's
    // transcript rule there, or a chat would only work in a checkout.
    let repo = tempfile::tempdir().expect("repo dir");
    start_run(repo.path());
    let home = tempfile::tempdir().expect("home dir");
    write_settings(home.path(), "claude");
    let state = tempfile::tempdir().expect("state dir");
    let app = App::prepare(repo.path(), PORT, &Actor::Human, state.path(), None)
        .expect("prepare")
        .with_home(home.path().to_path_buf())
        .with_transcript_roots(shprd_agents::transcript::Roots::at(home.path()))
        .with_data_dir(shprd_agents::data::DataDir::resolve(None, None));
    let token = std::fs::read_to_string(app.info().token_path)
        .expect("the token file")
        .trim()
        .to_string();
    let fixture = Fixture {
        app,
        token,
        repo,
        home,
        state,
        recorder: Arc::new(Recorder::default()),
    };
    let reply = fixture.chat("coordinator", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["program"], "claude");
    assert!(
        reply.note().contains("has not written a session"),
        "the program's transcript rule was found, so the only thing missing is a session: {}",
        reply.note()
    );
}

#[tokio::test]
async fn a_coordinator_with_no_program_says_which_key_to_set() {
    let repo = tempfile::tempdir().expect("repo dir");
    start_run(repo.path());
    let home = tempfile::tempdir().expect("home dir");
    let fixture = Fixture::prepared(repo, home);
    let reply = fixture.chat("coordinator", "").await;
    assert!(
        reply.note().contains("roles.coordinator.agent"),
        "the advice names the key the settings model uses: {}",
        reply.note()
    );
}

#[tokio::test]
async fn a_role_that_is_not_the_coordinator_is_not_the_coordinators_agent() {
    // `orchestrator` is not a role id the settings model uses: a person's
    // custom helper by that name must not become the chat's agent, which is
    // exactly what the first cut of this route did.
    let repo = tempfile::tempdir().expect("repo dir");
    start_run(repo.path());
    let home = tempfile::tempdir().expect("home dir");
    write_settings_toml(
        home.path(),
        "[roles.orchestrator]\nagent = \"claude\"\nkind = \"helper\"\n",
    );
    let fixture = Fixture::prepared(repo, home);
    let reply = fixture.chat("coordinator", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["program"], Value::Null);
    assert!(
        reply.note().contains("no coordinator program is set"),
        "the helper role is not the coordinator: {}",
        reply.note()
    );
}

#[tokio::test]
async fn a_custom_role_of_kind_coordinator_is_the_coordinators_agent() {
    // A role of kind `coordinator` is the coordinator wherever it sits in the
    // order, which is how `shprd doctor` reads it too.
    let repo = tempfile::tempdir().expect("repo dir");
    start_run(repo.path());
    let home = tempfile::tempdir().expect("home dir");
    write_settings_toml(
        home.path(),
        "[roles]\norder = [\"lead\", \"coordinator\", \"worker\", \"reviewer\", \"backup\"]\n\n\
         [roles.lead]\nagent = \"claude\"\nkind = \"coordinator\"\n",
    );
    let fixture = Fixture::prepared(repo, home);
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "hello")]);
    let reply = fixture.chat("coordinator", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["program"], "claude");
    assert_eq!(reply.messages()[0]["text"], "hello");
}

#[tokio::test]
async fn an_agent_that_never_wrote_a_session_says_so() {
    let fixture = Fixture::new("claude");
    let reply = fixture.chat("coordinator", "").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(
        reply.note().contains("has not written a session"),
        "{}",
        reply.note()
    );
}

#[tokio::test]
async fn sending_types_the_line_into_the_coordinators_pane() {
    let fixture = Fixture::new("claude");
    let reply = fixture
        .send(
            Call::post(
                "/api/chat",
                json!({"space": "coordinator", "text": "  hello  "}),
            )
            .with_token(&fixture.token)
            .with_write_header(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["sent"], true);
    assert_eq!(
        fixture.recorder.lines(),
        [(None, "hello".to_string())],
        "the coordinator is the space with no task id, and its words are trimmed"
    );
}

/// How many `run_started` events a repository's log holds.
fn runs_started(repo: &Path) -> usize {
    std::fs::read_to_string(repo.join(".shprd").join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("\"run_started\""))
        .count()
}

/// A service over a fresh repository with no run open.
fn fresh_space(git: bool) -> Fixture {
    let repo = tempfile::tempdir().expect("repo dir");
    if git {
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(repo.path())
                .status()
                .unwrap()
                .success()
        );
    }
    let home = tempfile::tempdir().expect("home dir");
    write_settings(home.path(), "claude");
    Fixture::prepared(repo, home)
}

fn chat_call(fixture: &Fixture) -> Call {
    Call::post(
        "/api/chat",
        json!({"space": "coordinator", "text": "build me a thing"}),
    )
    .with_token(&fixture.token)
    .with_write_header()
}

#[tokio::test]
async fn the_first_message_to_the_coordinator_opens_the_run_by_itself() {
    let fixture = fresh_space(false);
    assert_eq!(runs_started(fixture.repo.path()), 0);
    let reply = fixture.send(chat_call(&fixture)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(runs_started(fixture.repo.path()), 1, "a run opened");
    assert_eq!(fixture.recorder.lines().len(), 1, "and the line was typed");
    // A second message finds the run open and opens nothing more.
    let again = fixture.send(chat_call(&fixture)).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(runs_started(fixture.repo.path()), 1);
}

/// A start's baseline gates take tens of seconds, so a send that finds no run
/// answers and types at once, and the start finishes behind it.
#[tokio::test]
async fn a_slow_run_start_never_holds_the_chat_send() {
    let repo = tempfile::tempdir().expect("repo dir");
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=shprd test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "shprd test 2099",
        ],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .status()
                .unwrap()
                .success()
        );
    }
    let home = tempfile::tempdir().expect("home dir");
    write_settings(home.path(), "claude");
    let mut fixture = Fixture::prepared(repo, home);
    let started: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&started);
    let run: shprd_server::RunVerb = Arc::new(move |_repo: &Path, verb: &str| {
        std::thread::sleep(std::time::Duration::from_secs(3));
        seen.lock().expect("lock").push(verb.to_string());
        Ok(())
    });
    fixture.app = fixture.app.with_engine(
        shprd_server::Engine::new(Arc::new(|_, _| Ok(String::new()))).with_run_verb(run),
    );
    let began = std::time::Instant::now();
    let reply = fixture.send(chat_call(&fixture)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(
        began.elapsed() < std::time::Duration::from_secs(2),
        "the send waited for the run start: {:?}",
        began.elapsed()
    );
    assert!(
        started.lock().expect("lock").is_empty(),
        "the start is still running behind the send"
    );
    // The line reaches the coordinator while the start is still going.
    for _ in 0..50 {
        if !fixture.recorder.lines().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(fixture.recorder.lines().len(), 1, "the line was typed");
}

#[tokio::test]
async fn a_message_to_a_space_with_an_open_run_opens_no_other() {
    let fixture = Fixture::new("claude");
    assert_eq!(runs_started(fixture.repo.path()), 1);
    let reply = fixture.send(chat_call(&fixture)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        runs_started(fixture.repo.path()),
        1,
        "the earlier run stands"
    );
}

#[tokio::test]
async fn a_repository_that_cannot_hold_a_run_refuses_in_plain_words_and_posts_it() {
    // A git repository with no commit has no branch to base a run on.
    let fixture = fresh_space(true);
    let reply = fixture.send(chat_call(&fixture)).await;
    assert!(!reply.status.is_success(), "{}", reply.body);
    let text = reply.body.to_string();
    assert!(text.contains("no run can start yet"), "{text}");
    assert!(!text.contains("shprd "), "no command in the reason: {text}");
    assert_eq!(runs_started(fixture.repo.path()), 0);
    assert!(fixture.recorder.lines().is_empty(), "nothing was typed");
    let log = std::fs::read_to_string(fixture.repo.path().join(".shprd").join("events.jsonl"))
        .expect("the log");
    assert!(
        log.contains("no run can start yet"),
        "the reason is on the board as a notice: {log}"
    );
}

#[tokio::test]
async fn an_attachment_is_copied_into_the_agents_folder_and_named_by_path() {
    let fixture = Fixture::new("claude");
    // The repository is one git knows, so "never committed" can be asked of git.
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(fixture.repo.path())
            .status()
            .unwrap()
            .success()
    );
    let picked = tempfile::tempdir().unwrap();
    let file = picked.path().join("my notes.txt");
    std::fs::write(&file, "the secret word is teal").unwrap();
    let reply = fixture
        .send(
            Call::post(
                "/api/chat",
                json!({
                    "space": "coordinator",
                    "text": "what is in the attachment?",
                    "attachments": [{"path": file.display().to_string()}],
                }),
            )
            .with_token(&fixture.token)
            .with_write_header(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let lines = fixture.recorder.lines();
    assert_eq!(lines.len(), 1);
    let typed = &lines[0].1;
    assert!(
        typed.starts_with("what is in the attachment?\n\nAttached file"),
        "{typed}"
    );
    let path = typed.lines().last().unwrap();
    assert!(
        std::path::Path::new(path).starts_with(fixture.repo.path().join(".shprd/attachments")),
        "{path}"
    );
    assert!(!path.contains(' '), "no quoting needed: {path}");
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "the secret word is teal"
    );
    let ignored = std::process::Command::new("git")
        .args(["check-ignore", "-q", path])
        .current_dir(fixture.repo.path())
        .status()
        .unwrap();
    assert!(ignored.success(), "git must ignore {path}");
}

#[tokio::test]
async fn files_alone_are_a_message_and_a_missing_file_refuses_everything() {
    let fixture = Fixture::new("claude");
    let picked = tempfile::tempdir().unwrap();
    let file = picked.path().join("a.png");
    std::fs::write(&file, [1, 2, 3]).unwrap();
    let alone = fixture
        .send(
            Call::post(
                "/api/chat",
                json!({"space": "coordinator", "text": "", "attachments": [{"path": file.display().to_string()}]}),
            )
            .with_token(&fixture.token)
            .with_write_header(),
        )
        .await;
    assert_eq!(alone.status, StatusCode::OK, "{}", alone.body);
    assert!(fixture.recorder.lines()[0].1.starts_with("Attached file"));
    let gone = fixture
        .send(
            Call::post(
                "/api/chat",
                json!({"space": "coordinator", "text": "x", "attachments": [{"path": "/nonexistent/zzz.txt"}]}),
            )
            .with_token(&fixture.token)
            .with_write_header(),
        )
        .await;
    assert_eq!(gone.status, StatusCode::BAD_REQUEST, "{}", gone.body);
    assert_eq!(fixture.recorder.lines().len(), 1, "nothing was typed");
}

#[tokio::test]
async fn a_refused_send_leaves_no_attachment_copies_behind() {
    let repo = tempfile::tempdir().expect("repo dir");
    start_run(repo.path());
    let home = tempfile::tempdir().expect("home dir");
    write_settings(home.path(), "claude");
    let recorder = Arc::new(Recorder {
        refuse: true,
        ..Recorder::default()
    });
    let fixture = Fixture::prepared_with(repo, home, recorder);
    let picked = tempfile::tempdir().unwrap();
    let file = picked.path().join("a.txt");
    std::fs::write(&file, "x").unwrap();
    let reply = fixture
        .send(
            Call::post(
                "/api/chat",
                json!({"space": "coordinator", "text": "hi", "attachments": [{"path": file.display().to_string()}]}),
            )
            .with_token(&fixture.token)
            .with_write_header(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    let left = std::fs::read_dir(fixture.repo.path().join(".shprd/attachments"))
        .map_or(0, Iterator::count);
    assert_eq!(left, 0, "the refused message's copies were removed");
}

#[tokio::test]
async fn stop_presses_escape_in_the_coordinators_pane_and_is_a_write() {
    let fixture = Fixture::new("claude");
    let reply = fixture
        .send(
            Call::post("/api/chat/stop", json!({"space": "coordinator"}))
                .with_token(&fixture.token)
                .with_write_header(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["stopped"], true);
    assert_eq!(*fixture.recorder.stops.lock().unwrap(), [None]);
    let no_header = fixture
        .send(
            Call::post("/api/chat/stop", json!({"space": "coordinator"}))
                .with_token(&fixture.token),
        )
        .await;
    assert_eq!(no_header.status, StatusCode::FORBIDDEN);
    assert_eq!(fixture.recorder.stops.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn sending_to_a_task_names_that_task_and_an_unknown_one_is_refused_before_typing() {
    let fixture = Fixture::new("claude");
    let worktree = fixture.home.path().join("worktrees").join("T1");
    std::fs::create_dir_all(&worktree).unwrap();
    fixture.spawn_task("T1", "claude", &worktree);
    let reply = fixture
        .send(
            Call::post(
                "/api/chat",
                json!({"space": "T1", "text": "how is it going?"}),
            )
            .with_token(&fixture.token)
            .with_write_header(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        fixture.recorder.lines(),
        [(Some("T1".to_string()), "how is it going?".to_string())]
    );
    let refused = fixture
        .send(
            Call::post("/api/chat", json!({"space": "T404", "text": "hello"}))
                .with_token(&fixture.token)
                .with_write_header(),
        )
        .await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND);
    assert_eq!(
        fixture.recorder.lines().len(),
        1,
        "nothing was typed for a task that does not exist"
    );
}

#[tokio::test]
async fn sending_an_empty_line_is_refused() {
    let fixture = Fixture::new("claude");
    let reply = fixture
        .send(
            Call::post("/api/chat", json!({"space": "coordinator", "text": "   "}))
                .with_token(&fixture.token)
                .with_write_header(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert!(fixture.recorder.lines().is_empty());
}

#[tokio::test]
async fn sending_is_a_write_so_it_needs_the_header_the_token_and_a_body_of_json() {
    let fixture = Fixture::new("claude");
    let no_header = fixture
        .send(
            Call::post("/api/chat", json!({"space": "coordinator", "text": "hi"}))
                .with_token(&fixture.token),
        )
        .await;
    assert_eq!(no_header.status, StatusCode::FORBIDDEN);
    let no_token = fixture
        .send(
            Call::post("/api/chat", json!({"space": "coordinator", "text": "hi"}))
                .with_write_header(),
        )
        .await;
    assert_eq!(no_token.status, StatusCode::UNAUTHORIZED);
    let not_json = Call {
        method: Method::POST,
        uri: "/api/chat".to_string(),
        token: Some(fixture.token.clone()),
        write_header: true,
        body: None,
    };
    let malformed = fixture.send(not_json).await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
    assert!(fixture.recorder.lines().is_empty());
}

#[tokio::test]
async fn a_service_with_no_host_refuses_a_send_instead_of_pretending() {
    let repo = tempfile::tempdir().expect("repo dir");
    start_run(repo.path());
    let home = tempfile::tempdir().expect("home dir");
    write_settings(home.path(), "claude");
    let state = tempfile::tempdir().expect("state dir");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let app = App::prepare(repo.path(), PORT, &Actor::Human, state.path(), None)
        .expect("prepare")
        .with_home(home.path().to_path_buf())
        .with_data(data);
    let token = std::fs::read_to_string(app.info().token_path)
        .expect("the token file")
        .trim()
        .to_string();
    let fixture = Fixture {
        app,
        token,
        repo,
        home,
        state,
        recorder: Arc::new(Recorder::default()),
    };
    let reply = fixture
        .send(
            Call::post("/api/chat", json!({"space": "coordinator", "text": "hi"}))
                .with_token(&fixture.token)
                .with_write_header(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    assert!(
        reply.body["message"]
            .as_str()
            .unwrap()
            .contains("Nothing was sent")
    );
    assert!(fixture.recorder.lines().is_empty() || fixture.recorder.refuse);
}

#[tokio::test]
async fn a_host_that_refuses_the_write_is_a_refusal_with_the_reason() {
    let fixture = Fixture::new("claude").with_a_refusing_host();
    let reply = fixture
        .send(
            Call::post("/api/chat", json!({"space": "coordinator", "text": "hi"}))
                .with_token(&fixture.token)
                .with_write_header(),
        )
        .await;
    assert!(
        reply.body["message"]
            .as_str()
            .unwrap()
            .contains("no open pane for the coordinator"),
        "{}",
        reply.body
    );
}

#[tokio::test]
async fn a_service_reads_only_the_home_it_was_given() {
    // The service's home is a temp dir with no session at all. The developer's
    // real records are never read, even though this machine has plenty: the
    // answer is the empty one, not somebody else's conversation.
    let repo = tempfile::tempdir().expect("repo dir");
    start_run(repo.path());
    let home = tempfile::tempdir().expect("home dir");
    write_settings(home.path(), "claude");
    let fixture = Fixture::prepared(repo, home);
    let reply = fixture.chat("coordinator", "").await;
    assert!(reply.messages().is_empty());
    assert_eq!(reply.body["session"], Value::Null);
}

#[tokio::test]
async fn the_state_directory_is_not_the_session_directory() {
    // A guard for the fixture itself: the state directory holds `service.json`,
    // and the session lives under the home, so a page read from the wrong root
    // would be a missing session rather than somebody else's conversation.
    let fixture = Fixture::new("claude");
    assert!(fixture.state.path().join("service.json").exists());
    assert!(
        fixture
            .coordinator_record()
            .to_string_lossy()
            .contains("/.claude/"),
        "the session is found through the recorded home, never the state directory"
    );
}

/// The gate's bug, as a route test: a service whose settings home is one
/// directory and whose agents run with another reads the transcript from the
/// agents' home. `SHPRD_HOME` (the settings home) is never where a CLI writes a
/// session, so a chat that looked there answered "has not written a session"
/// while the session sat in the real `~/.claude`.
#[tokio::test]
async fn a_transcript_is_read_from_the_home_the_agent_ran_with() {
    let repo = tempfile::tempdir().expect("repo dir");
    start_run(repo.path());
    // The engine's own home, which holds the settings and no sessions at all.
    let home = tempfile::tempdir().expect("home dir");
    write_settings(home.path(), "claude");
    // The home the agent CLI really ran with, which is where its record is.
    let agent_home = tempfile::tempdir().expect("agent home");
    let state = tempfile::tempdir().expect("state dir");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let app = App::prepare(repo.path(), PORT, &Actor::Human, state.path(), None)
        .expect("prepare")
        .with_home(home.path().to_path_buf())
        .with_data(data)
        .with_transcript_roots(shprd_agents::transcript::Roots::at(agent_home.path()));
    let token = std::fs::read_to_string(app.info().token_path)
        .expect("the token file")
        .trim()
        .to_string();
    let fixture = Fixture {
        app,
        token,
        repo,
        home,
        state,
        recorder: Arc::new(Recorder::default()),
    };
    // The session is written under the *agent* home, in the folder Claude Code's
    // own fold names (which turns this temp path's underscores into `-`).
    let slug = cwd_slug(TranscriptFormat::ClaudeJsonl, fixture.repo.path());
    let dir = agent_home
        .path()
        .join(".claude")
        .join("projects")
        .join(slug);
    std::fs::create_dir_all(&dir).unwrap();
    let record = dir.join("real.jsonl");
    std::fs::write(
        &record,
        format!(
            "{}\n",
            json!({
                "type": "user",
                "isSidechain": false,
                "timestamp": "2026-11-04T10:00:00.000Z",
                "message": {"role": "user", "content": "What does the gate say?"},
            })
        ),
    )
    .unwrap();
    // Nothing was written under the settings home, so a chat that used it would
    // find nothing.
    assert!(!fixture.home.path().join(".claude").exists());
    let reply = fixture.chat("coordinator", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["session"], "real");
    assert_eq!(reply.messages().len(), 1, "{}", reply.body);
    assert_eq!(reply.messages()[0]["text"], "What does the gate say?");
}

/// A service that was told no roots says so rather than looking in a directory
/// that can never hold a session.
#[tokio::test]
async fn a_service_with_no_agent_roots_says_it_was_not_told() {
    let repo = tempfile::tempdir().expect("repo dir");
    start_run(repo.path());
    let home = tempfile::tempdir().expect("home dir");
    write_settings(home.path(), "claude");
    let state = tempfile::tempdir().expect("state dir");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let app = App::prepare(repo.path(), PORT, &Actor::Human, state.path(), None)
        .expect("prepare")
        .with_home(home.path().to_path_buf())
        .with_data(data);
    let token = std::fs::read_to_string(app.info().token_path)
        .expect("the token file")
        .trim()
        .to_string();
    let fixture = Fixture {
        app,
        token,
        repo,
        home,
        state,
        recorder: Arc::new(Recorder::default()),
    };
    let reply = fixture.chat("coordinator", "").await;
    assert_eq!(
        reply.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        reply.body
    );
    assert!(
        reply.body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not told the home"),
        "{}",
        reply.body
    );
}

/// A task's space reads pi's session the same way its coordinator's does: the
/// program's own folder under the home the agent ran with, and the worktree as
/// the directory the session belongs to.
#[tokio::test]
async fn a_task_space_reads_a_pi_session_from_its_worktree() {
    let fixture = Fixture::new("claude");
    let worktree = fixture.home.path().join("worktrees").join("T2");
    std::fs::create_dir_all(&worktree).unwrap();
    fixture.spawn_task("T2", "pi", &worktree);
    let slug = cwd_slug(TranscriptFormat::PiJsonl, &worktree);
    let dir = fixture
        .home
        .path()
        .join(".pi")
        .join("agent")
        .join("sessions")
        .join(slug);
    std::fs::create_dir_all(&dir).unwrap();
    let header = json!({
        "type": "session",
        "version": 3,
        "id": "worker",
        "timestamp": "2026-11-04T10:00:00.000Z",
        "cwd": worktree.display().to_string(),
    });
    let line = json!({
        "type": "message",
        "id": "u1",
        "message": {
            "role": "user",
            "timestamp": 1_794_616_780_000i64,
            "content": [{"type": "text", "text": "T2 is done."}],
        },
    });
    std::fs::write(
        dir.join("2026-11-04T10-00-00-000Z_worker.jsonl"),
        format!("{header}\n{line}\n"),
    )
    .unwrap();
    let reply = fixture.chat("T2", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["program"], "pi");
    assert_eq!(reply.body["session"], "2026-11-04T10-00-00-000Z_worker");
    assert_eq!(reply.messages().len(), 1, "{}", reply.body);
    assert_eq!(reply.messages()[0]["text"], "T2 is done.");
}

/// A task's space reads an OpenCode database session, picked by the worktree the
/// session row names rather than by being the newest on the machine.
#[tokio::test]
async fn a_task_space_reads_an_opencode_database_session_from_its_worktree() {
    let fixture = Fixture::new("claude");
    let worktree = fixture.home.path().join("worktrees").join("T3");
    std::fs::create_dir_all(&worktree).unwrap();
    fixture.spawn_task("T3", "opencode", &worktree);
    let dir = fixture
        .home
        .path()
        .join(".local")
        .join("share")
        .join("opencode");
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("opencode.db");
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT NOT NULL,
                time_updated INTEGER NOT NULL);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL, data TEXT NOT NULL);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
                session_id TEXT NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL);",
        )
        .unwrap();
    // A newer session for another directory, which must not win.
    connection
        .execute(
            "INSERT INTO session VALUES ('ses_elsewhere', '/work/other', 9999999999)",
            (),
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO session VALUES ('ses_task', ?1, 5)",
            (worktree.display().to_string(),),
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO message VALUES ('msg_1', 'ses_task', 1, ?1)",
            (r#"{"role":"assistant","time":{"created":1000}}"#,),
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO part VALUES ('prt_1', 'msg_1', 'ses_task', 1, ?1)",
            (r#"{"type":"text","text":"T3 is done."}"#,),
        )
        .unwrap();
    drop(connection);
    let reply = fixture.chat("T3", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["program"], "opencode");
    assert_eq!(reply.body["session"], "ses_task");
    assert_eq!(reply.messages().len(), 1, "{}", reply.body);
    assert_eq!(reply.messages()[0]["text"], "T3 is done.");
}

/// SHPR-65 bug 5: the chat shows the agent Send reaches. An older conversation in
/// the same folder (the person's own, or the last coordinator's) is not it.
#[tokio::test]
async fn the_coordinators_chat_is_the_conversation_it_began_not_an_older_one_in_the_folder() {
    let repo = tempfile::tempdir().expect("repo dir");
    start_run(repo.path());
    let home = tempfile::tempdir().expect("home dir");
    write_settings(home.path(), "claude");
    // An older Claude Code conversation in the repository's folder.
    let first = Fixture::prepared(repo, home);
    first.write_session(first.repo.path(), "older.jsonl", &[(true, "an old chat")]);
    std::thread::sleep(std::time::Duration::from_millis(1_600));
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let Fixture { repo, home, .. } = first;
    let fixture = Fixture::prepared_with(
        repo,
        home,
        Arc::new(Recorder {
            started_ms: Some(started),
            ..Recorder::default()
        }),
    );

    let reply = fixture.chat("coordinator", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(
        reply.messages().is_empty(),
        "the old chat is not shown: {}",
        reply.body
    );
    assert!(
        reply.note().contains("has not said anything yet"),
        "{}",
        reply.note()
    );

    // Its own first turn begins a session, and that is what the chat shows.
    fixture.write_session(
        fixture.repo.path(),
        "mine.jsonl",
        &[(true, "<shprd-news task=\"T7\" event=\"needs-you\">T7 needs you: pick one (Add pow)</shprd-news>"), (false, "Noted.")],
    );
    let reply = fixture.chat("coordinator", "").await;
    assert_eq!(reply.body["session"], "mine", "{}", reply.body);
    assert_eq!(reply.messages().len(), 2);
    // The news line the service typed is news, not raw tags.
    assert_eq!(reply.messages()[0]["role"], "news");
    assert_eq!(
        reply.messages()[0]["text"],
        "T7 needs you: pick one (Add pow)"
    );
    assert_eq!(reply.messages()[1]["role"], "assistant");
}

/// SHPR-88: with no shprd coordinator running, the chat shows nothing from the
/// folder: the newest conversation there is another product's Assistant (it
/// has the same folder and the same program), and it is never shown as shprd's.
#[tokio::test]
async fn no_coordinator_running_means_no_conversation_not_the_newest_one_in_the_folder() {
    let repo = tempfile::tempdir().expect("repo dir");
    start_run(repo.path());
    let home = tempfile::tempdir().expect("home dir");
    write_settings(home.path(), "claude");
    let first = Fixture::prepared(repo, home);
    // Another product's Assistant wrote this one, in the repository's folder.
    first.write_session(
        first.repo.path(),
        "assistant.jsonl",
        &[(true, "hello Assistant"), (false, "hi")],
    );
    let Fixture { repo, home, .. } = first;
    let fixture = Fixture::prepared_with(
        repo,
        home,
        Arc::new(Recorder {
            running: Some(false),
            ..Recorder::default()
        }),
    );
    let reply = fixture.chat("coordinator", "").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(reply.messages().is_empty(), "{}", reply.body);
    assert!(reply.body["session"].is_null(), "{}", reply.body);
    assert!(reply.note().contains("isn't running"), "{}", reply.note());
}

fn answer_call(fixture: &Fixture, body: Value) -> Call {
    Call::post("/api/chat/answer", body)
        .with_token(&fixture.token)
        .with_write_header()
}

#[tokio::test]
async fn a_waiting_question_is_on_the_page_from_the_first_read_and_goes_when_answered() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    assert!(fixture.chat("coordinator", "").await.body["question"].is_null());
    fixture.ask_question("toolu_1");
    // A fresh read (a chat opened now, or after a restart) finds it in the record.
    let reply = fixture.chat("coordinator", "").await;
    let question = &reply.body["question"];
    assert_eq!(question["id"], "toolu_1");
    let first = &question["questions"][0];
    assert_eq!(first["header"], "Host");
    assert_eq!(first["question"], "Set the host to herdr-desktop?");
    assert_eq!(first["options"][1]["label"], "No");
    assert_eq!(first["options"][1]["description"], "leave it");
    assert_eq!(first["options"][1]["preview"], "");
    assert_eq!(first["multi_select"], false);
    fixture.append_line(json!({
        "type": "user", "isSidechain": false,
        "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "No"}
        ]},
    }));
    assert!(fixture.chat("coordinator", "").await.body["question"].is_null());
}

#[tokio::test]
async fn answering_a_choice_presses_down_to_its_row_then_enter() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    fixture.ask_question("toolu_1");
    let reply = fixture
        .send(answer_call(
            &fixture,
            json!({"space": "coordinator", "id": "toolu_1", "answers": [{"options": [2]}]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        *fixture.recorder.answers.lock().unwrap(),
        [(
            None,
            vec![
                AnswerStep::Key(TermKey::Down),
                AnswerStep::Key(TermKey::Enter)
            ]
        )]
    );
}

/// `option` counts from 1: the first option presses Enter on the row the cursor
/// starts on, the last presses Down once per option before it, and 0 is refused.
#[tokio::test]
async fn the_first_and_last_options_are_accepted_and_option_zero_is_refused() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    fixture.ask_question("toolu_1");
    for option in [1, 2] {
        let reply = fixture
            .send(answer_call(
                &fixture,
                json!({"space": "coordinator", "id": "toolu_1", "answers": [{"options": [option]}]}),
            ))
            .await;
        assert_eq!(
            reply.status,
            StatusCode::OK,
            "option {option}: {}",
            reply.body
        );
    }
    let zero = fixture
        .send(answer_call(
            &fixture,
            json!({"space": "coordinator", "id": "toolu_1", "answers": [{"options": [0]}]}),
        ))
        .await;
    assert_eq!(zero.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        *fixture.recorder.answers.lock().unwrap(),
        [
            (None, vec![AnswerStep::Key(TermKey::Enter)]),
            (
                None,
                vec![
                    AnswerStep::Key(TermKey::Down),
                    AnswerStep::Key(TermKey::Enter)
                ]
            ),
        ]
    );
}

#[tokio::test]
async fn answering_with_words_goes_to_type_something_types_them_and_presses_enter() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    fixture.ask_question("toolu_1");
    let reply = fixture
        .send(answer_call(
            &fixture,
            json!({"space": "coordinator", "id": "toolu_1", "answers": [{"text": " later,\nplease "}]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    // Two options, so "Type something" is the third row: two Downs, then the words typed in place.
    assert_eq!(
        *fixture.recorder.answers.lock().unwrap(),
        [(
            None,
            vec![
                AnswerStep::Key(TermKey::Down),
                AnswerStep::Key(TermKey::Down),
                AnswerStep::Text("later, please".to_string()),
                AnswerStep::Key(TermKey::Enter),
            ]
        )]
    );
}

#[tokio::test]
async fn an_answer_to_a_question_that_is_not_waiting_presses_nothing() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    fixture.ask_question("toolu_1");
    let stale = fixture
        .send(answer_call(
            &fixture,
            json!({"space": "coordinator", "id": "toolu_0", "answers": [{"options": [1]}]}),
        ))
        .await;
    assert_eq!(stale.status, StatusCode::CONFLICT);
    let beyond = fixture
        .send(answer_call(
            &fixture,
            json!({"space": "coordinator", "id": "toolu_1", "answers": [{"options": [3]}]}),
        ))
        .await;
    assert_eq!(beyond.status, StatusCode::BAD_REQUEST);
    let no_header = fixture
        .send(
            Call::post(
                "/api/chat/answer",
                json!({"space": "coordinator", "id": "toolu_1", "answers": [{"options": [1]}]}),
            )
            .with_token(&fixture.token),
        )
        .await;
    assert_eq!(no_header.status, StatusCode::FORBIDDEN);
    assert!(fixture.recorder.answers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_send_while_a_question_waits_is_a_typed_question_waiting_and_types_nothing() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    fixture.ask_question("toolu_1");
    let reply = fixture
        .send(
            Call::post(
                "/api/chat",
                json!({"space": "coordinator", "text": "hello"}),
            )
            .with_token(&fixture.token)
            .with_write_header(),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert_eq!(reply.body["code"], "question_waiting");
    assert!(
        !reply.body["message"]
            .as_str()
            .unwrap()
            .contains("herdr-core"),
        "the raw host error is never shown: {}",
        reply.body
    );
    assert!(fixture.recorder.lines().is_empty());
}

#[tokio::test]
async fn a_three_question_dialog_is_one_page_field_with_every_card() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    fixture.ask_three("toolu_3");
    let reply = fixture.chat("coordinator", "").await;
    let dialog = &reply.body["question"];
    assert_eq!(dialog["id"], "toolu_3");
    let cards = dialog["questions"].as_array().unwrap();
    assert_eq!(cards.len(), 3);
    assert_eq!(cards[1]["header"], "Extras");
    assert_eq!(cards[1]["multi_select"], true);
    assert_eq!(cards[1]["options"][0]["preview"], "$ logs --tail\n  ok");
    assert_eq!(cards[2]["options"][1]["label"], "us");
}

/// Three questions, a pick-several in the middle, a typed answer to the last:
/// the keys are pressed in dialog order, each tab left with its own key, and
/// the Submit tab takes the Enter.
#[tokio::test]
async fn a_three_question_dialog_is_answered_in_order_with_ticks_words_and_a_submit() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    fixture.ask_three("toolu_3");
    let reply = fixture
        .send(answer_call(
            &fixture,
            json!({"space": "coordinator", "id": "toolu_3", "answers": [
                {"options": [2]},
                {"options": [3, 1]},
                {"text": "ap-south"},
            ]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    use AnswerStep::Key;
    assert_eq!(
        *fixture.recorder.answers.lock().unwrap(),
        [(
            None,
            vec![
                // Q1: Render.
                Key(TermKey::Down),
                Key(TermKey::Enter),
                // Q2: Logs (row 0) and Alerts (row 2), then down past "Type
                // something" (row 3) to Next (row 4), and Enter.
                Key(TermKey::Space),
                Key(TermKey::Down),
                Key(TermKey::Down),
                Key(TermKey::Space),
                Key(TermKey::Down),
                Key(TermKey::Down),
                Key(TermKey::Enter),
                // Q3: words, on the row after the two options.
                Key(TermKey::Down),
                Key(TermKey::Down),
                AnswerStep::Text("ap-south".to_string()),
                Key(TermKey::Enter),
                // Submit.
                Key(TermKey::Enter),
            ]
        )]
    );
}

#[tokio::test]
async fn a_dialog_answer_must_cover_every_question_and_take_one_choice_for_a_pick_one() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    fixture.ask_three("toolu_3");
    for answers in [
        json!([{"options": [1]}, {"options": [1]}]),
        json!([{"options": [1, 2]}, {"options": [1]}, {"options": [1]}]),
        json!([{"options": [1]}, {}, {"options": [1]}]),
        json!([{"options": [1], "text": "both"}, {"options": [1]}, {"options": [1]}]),
    ] {
        let reply = fixture
            .send(answer_call(
                &fixture,
                json!({"space": "coordinator", "id": "toolu_3", "answers": answers}),
            ))
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    }
    assert!(fixture.recorder.answers.lock().unwrap().is_empty());
}

/// The person answers in the terminal while the chat still shows the cards: the
/// record says so, the chat's answer is refused, and no key is pressed.
#[tokio::test]
async fn a_dialog_answered_in_the_terminal_meanwhile_presses_nothing_and_its_cards_go() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    fixture.ask_three("toolu_3");
    assert!(!fixture.chat("coordinator", "").await.body["question"].is_null());
    fixture.append_line(json!({
        "type": "user", "isSidechain": false,
        "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_3", "content": "answered"}
        ]},
    }));
    let late = fixture
        .send(answer_call(
            &fixture,
            json!({"space": "coordinator", "id": "toolu_3", "answers": [
                {"options": [1]}, {"options": [1]}, {"options": [1]},
            ]}),
        ))
        .await;
    assert_eq!(late.status, StatusCode::CONFLICT, "{}", late.body);
    assert!(fixture.recorder.answers.lock().unwrap().is_empty());
    assert!(fixture.chat("coordinator", "").await.body["question"].is_null());
}

/// A lone pick-several question has the Next row and the review tab too.
#[tokio::test]
async fn a_lone_pick_several_question_ticks_rows_then_moves_on_and_submits() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    fixture.append_line(json!({
        "type": "assistant", "isSidechain": false,
        "message": {"role": "assistant", "content": [{
            "type": "tool_use", "id": "toolu_m", "name": "AskUserQuestion",
            "input": {"questions": [{"header": "Extras", "question": "Which?", "multiSelect": true,
                "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}]}]},
        }]},
    }));
    let reply = fixture
        .send(answer_call(
            &fixture,
            json!({"space": "coordinator", "id": "toolu_m", "answers": [{"options": [2]}]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        *fixture.recorder.answers.lock().unwrap(),
        [(
            None,
            vec![
                AnswerStep::Key(TermKey::Down),
                AnswerStep::Key(TermKey::Space),
                // Row 2 is "Type something", row 3 is Next.
                AnswerStep::Key(TermKey::Down),
                AnswerStep::Key(TermKey::Down),
                AnswerStep::Key(TermKey::Enter),
                // The review tab.
                AnswerStep::Key(TermKey::Enter),
            ]
        )]
    );
}

/// A pick-several question with a tick and words: the words go in the "Type
/// something" row, then down one to Next.
#[tokio::test]
async fn a_pick_several_question_takes_ticks_and_words_together() {
    let fixture = Fixture::new("claude");
    fixture.write_session(fixture.repo.path(), "s1.jsonl", &[(true, "go")]);
    fixture.append_line(json!({
        "type": "assistant", "isSidechain": false,
        "message": {"role": "assistant", "content": [{
            "type": "tool_use", "id": "toolu_w", "name": "AskUserQuestion",
            "input": {"questions": [{"header": "Extras", "question": "Which?", "multiSelect": true,
                "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}]}]},
        }]},
    }));
    let reply = fixture
        .send(answer_call(
            &fixture,
            json!({"space": "coordinator", "id": "toolu_w", "answers": [{"options": [1], "text": "and C"}]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    use AnswerStep::Key;
    assert_eq!(
        *fixture.recorder.answers.lock().unwrap(),
        [(
            None,
            vec![
                Key(TermKey::Space),
                Key(TermKey::Down),
                Key(TermKey::Down),
                AnswerStep::Text("and C".to_string()),
                Key(TermKey::Down),
                Key(TermKey::Enter),
                Key(TermKey::Enter),
            ]
        )]
    );
}
