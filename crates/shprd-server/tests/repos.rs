//! One service, several repositories: registration, routing by `?repo=`, the
//! refusals, and the sync that stops serving a repository whose space closed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use shprd_server::{Config, RepoFactory, RepoParts, ServerError, Service};
use tower::ServiceExt;

/// A factory that serves any folder as its own repository and starts nothing.
#[derive(Debug)]
struct Plain;

impl RepoFactory for Plain {
    fn root_of(&self, folder: &Path) -> PathBuf {
        folder.to_path_buf()
    }

    fn build(
        &self,
        _root: &Path,
        _folder: &Path,
        _hub: shprd_server::hub::Hub,
        _dir: &Path,
    ) -> Result<RepoParts, String> {
        Ok(RepoParts::default())
    }
}

struct Fixture {
    service: Service,
    token: String,
    state: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    let state = tempfile::tempdir().unwrap();
    let service = Service::start(Config::service(state.path().join("shprd"), Arc::new(Plain)))
        .await
        .expect("the service starts");
    let token = std::fs::read_to_string(&service.info().token_path)
        .unwrap()
        .trim()
        .to_string();
    Fixture {
        service,
        token,
        state,
    }
}

impl Fixture {
    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call_with_header(method, uri, body, ("x-shprd", "1"))
            .await
    }

    /// One request with `extra` in place of the default `x-shprd` header.
    async fn call_with_header(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
        extra: (&str, &str),
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1")
            .header("authorization", format!("Bearer {}", self.token))
            .header(extra.0, extra.1);
        // A person's call carries the user key beside the write header.
        if extra.0 == "x-shprd-user-key" {
            request = request.header("x-shprd", "1");
        }
        let body = match body {
            Some(body) => {
                request = request.header("content-type", "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let response = self
            .service
            .registry()
            .router()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

fn folder(name: &str) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::create_dir(&path).unwrap();
    let text = path.display().to_string();
    (dir, text)
}

#[tokio::test]
async fn repositories_are_registered_once_and_answered_by_their_own_slot() {
    let fx = fixture().await;
    let (_a, shop) = folder("shop");
    let (_b, blog) = folder("blog");

    let (status, one) = fx
        .call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    assert_eq!(status, StatusCode::OK, "{one}");
    let (_, again) = fx
        .call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    assert_eq!(one["id"], again["id"], "a repeat is the same repository");

    // With one repository registered a request that names none is its.
    let (status, _) = fx.call("GET", "/api/state", None).await;
    assert_eq!(status, StatusCode::OK);

    let (_, two) = fx
        .call("POST", "/api/repos", Some(json!({"folder": blog})))
        .await;
    assert_ne!(one["id"], two["id"]);
    let (status, body) = fx.call("GET", "/api/state", None).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "several repositories: name one: {body}"
    );
    // The asks list and an answer say the same in plain words, for the board to show.
    let (status, body) = fx.call("GET", "/api/asks", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("?repo="), "{body}");
    let (status, body) = fx
        .call(
            "POST",
            "/api/asks/answer",
            Some(json!({"task": "T1", "ask": "a", "answer": "yes"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // By id, by path, and by a folder inside the repository.
    let id = one["id"].as_str().unwrap();
    for key in [id.to_string(), shop.clone(), format!("{shop}/sub")] {
        let uri = format!("/api/state?repo={}", key.replace('/', "%2F"));
        let (status, _) = fx.call("GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{key}");
    }
    let (status, _) = fx.call("GET", "/api/state?repo=%2Fnowhere", None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "an unregistered path is never opened"
    );

    // Their change files are their own.
    assert_ne!(one["dir"], two["dir"]);
    assert!(
        Path::new(one["dir"].as_str().unwrap())
            .join("changes")
            .exists()
    );
}

#[tokio::test]
async fn a_sync_serves_exactly_the_layouts_folders() {
    let fx = fixture().await;
    let (_a, shop) = folder("shop");
    let (_b, blog) = folder("blog");
    let (_c, gone) = folder("gone");
    let (status, _) = fx
        .call(
            "PUT",
            "/api/repos",
            Some(json!({"folders": [shop, blog, gone]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, listed) = fx.call("GET", "/api/repos", None).await;
    assert_eq!(listed["repos"].as_array().unwrap().len(), 3);

    let (_, synced) = fx
        .call(
            "PUT",
            "/api/repos",
            Some(json!({"folders": [shop, blog, "/not/here"]})),
        )
        .await;
    assert_eq!(
        synced["repos"].as_array().unwrap().len(),
        2,
        "the closed space's repository is dropped"
    );
    assert_eq!(synced["failed"].as_array().unwrap().len(), 1, "{synced}");
    let uri = format!("/api/state?repo={}", gone.replace('/', "%2F"));
    assert_eq!(fx.call("GET", &uri, None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_request_without_the_token_learns_nothing_about_repositories() {
    let fx = fixture().await;
    let (_a, shop) = folder("shop");
    fx.call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    for uri in ["/api/state?repo=nope", "/api/repos"] {
        let response = fx
            .service
            .registry()
            .router()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("host", "127.0.0.1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{uri}");
    }
    drop(fx.state);
}

#[tokio::test]
async fn the_repository_list_carries_each_ones_task_count() {
    let fx = fixture().await;
    let (_a, shop) = folder("shop");
    fx.call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    let (status, listed) = fx.call("GET", "/api/repos", None).await;
    assert_eq!(status, StatusCode::OK);
    let repos = listed["repos"].as_array().unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(
        repos[0]["tasks"], 0,
        "a repository with no task says zero, so a window shows its empty state at once: {listed}"
    );
}

/// A factory whose repositories count how often their space was prepared.
#[derive(Debug)]
struct Counting(Arc<std::sync::atomic::AtomicUsize>);

impl RepoFactory for Counting {
    fn root_of(&self, folder: &Path) -> PathBuf {
        folder.to_path_buf()
    }

    fn build(
        &self,
        _root: &Path,
        _folder: &Path,
        _hub: shprd_server::hub::Hub,
        _dir: &Path,
    ) -> Result<RepoParts, String> {
        let count = Arc::clone(&self.0);
        Ok(RepoParts {
            prepare: Some(Arc::new(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })),
            ..RepoParts::default()
        })
    }
}

#[tokio::test]
async fn showing_a_repository_again_prepares_its_space_again() {
    // SHPR-80: a folder's space closed and added again is shown again; the window tells the
    // service, and the coordinator of the new space is started (the step is idempotent).
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let state = tempfile::tempdir().unwrap();
    let service = Service::start(Config::service(
        state.path().join("shprd"),
        Arc::new(Counting(Arc::clone(&count))),
    ))
    .await
    .expect("the service starts");
    let (_dir, shop) = folder("shop");
    let token = std::fs::read_to_string(&service.info().token_path)
        .unwrap()
        .trim()
        .to_string();
    for _ in 0..2 {
        let request = Request::builder()
            .method("POST")
            .uri("/api/repos")
            .header("host", "127.0.0.1")
            .header("authorization", format!("Bearer {token}"))
            .header("x-shprd", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({"folder": shop}).to_string()))
            .unwrap();
        let response = service.registry().router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        // The step runs on its own thread: let it finish before the next show.
        for _ in 0..100 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            if count.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    }
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// A factory whose repositories count how often they were retired.
#[derive(Debug)]
struct Retiring(
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<std::sync::atomic::AtomicBool>,
);

impl RepoFactory for Retiring {
    fn root_of(&self, folder: &Path) -> std::path::PathBuf {
        folder.to_path_buf()
    }

    fn build(
        &self,
        _root: &Path,
        _folder: &Path,
        _hub: shprd_server::hub::Hub,
        _dir: &Path,
    ) -> Result<RepoParts, String> {
        let count = Arc::clone(&self.0);
        Ok(RepoParts {
            retired: Some(Arc::clone(&self.1)),
            retire: Some(Arc::new(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })),
            ..RepoParts::default()
        })
    }
}

#[tokio::test]
async fn a_repository_whose_space_closed_is_retired_and_one_still_shown_is_not() {
    // SHPR-86: the window's layout sync no longer lists a closed space's folder;
    // the service drops the repository and stops the agents it started for it.
    let retired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let state = tempfile::tempdir().unwrap();
    let service = Service::start(Config::service(
        state.path().join("shprd"),
        Arc::new(Retiring(Arc::clone(&retired), Arc::clone(&flag))),
    ))
    .await
    .expect("the service starts");
    let (_a, shop) = folder("shop");
    let (_b, blog) = folder("blog");
    let registry = service.registry();
    registry.sync(&[shop.clone().into(), blog.clone().into()]);
    registry.sync(&[shop.clone().into()]);
    // Set before the retire step's own thread runs, so a preparation in flight stops.
    assert!(
        flag.load(std::sync::atomic::Ordering::SeqCst),
        "the retired flag is set as the repository is dropped"
    );
    for _ in 0..100 {
        if retired.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    assert_eq!(
        retired.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "only the folder that went away is retired"
    );
    assert_eq!(registry.list().len(), 1);
}

// ---- SHP-163: the person removes a space ----

/// Starts the service once a dropped one's state lock is really free.
///
/// Dropping a service closes its lock file, but the kernel frees the `flock` only
/// when the last reference to the open file goes. A parallel test that forks a
/// child while the old descriptor is open leaves the child holding the lock until
/// it execs, a few milliseconds later. The record names this test's own live pid,
/// so the second start rightly refuses at once with `AlreadyRunning`; the test
/// waits for the release instead, bounded, and fails if the lock never goes.
async fn start_once_released(config: Config) -> Service {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match Service::start(config.clone()).await {
            Err(ServerError::AlreadyRunning { .. } | ServerError::ShuttingDown { .. })
                if std::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            other => return other.expect("the service starts"),
        }
    }
}

/// A service with a home (so a person can set the password and hold the user key).
async fn with_home(state: &Path, home: &Path) -> Fixture {
    let mut config = Config::service(state.join("shprd"), Arc::new(Plain));
    config.home = Some(home.to_path_buf());
    let service = start_once_released(config).await;
    let token = std::fs::read_to_string(&service.info().token_path)
        .unwrap()
        .trim()
        .to_string();
    Fixture {
        service,
        token,
        state: tempfile::tempdir().unwrap(),
    }
}

/// Sets the login password and answers the user key the service wrote.
async fn person_key(fx: &Fixture, home: &Path) -> String {
    let (status, _) = fx
        .call(
            "POST",
            "/api/password",
            Some(json!({"password": "a long test passphrase"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    std::fs::read_to_string(shprd_remote::user_key_file(home))
        .unwrap()
        .trim()
        .to_string()
}

fn add_task(root: &str, id: &str, status_done: bool) {
    use shprd_core::event::{Actor, EventKind};
    use shprd_core::log::{EventLog, SystemClock};
    let path = Path::new(root).join(".shprd").join("events.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let fresh = !path.exists();
    let mut log = EventLog::open(&path).unwrap();
    if fresh {
        log.append(
            Actor::Human,
            EventKind::RunStarted {
                run_id: "r1".into(),
                repo: root.into(),
                base_branch: "main".into(),
                integration_branch: "integration/m1".into(),
            },
            &SystemClock,
        )
        .unwrap();
    }
    log.append(
        Actor::Human,
        EventKind::TaskAdded {
            task: id.into(),
            title: "shprd test".into(),
            scope: vec!["a.txt".into()],
            acceptance: vec!["it works".into()],
            tags: vec![],
            skills: vec![],
            deps: vec![],
        },
        &SystemClock,
    )
    .unwrap();
    if status_done {
        log.append(
            Actor::Human,
            EventKind::TaskDropped {
                task: id.into(),
                reason: "test".into(),
            },
            &SystemClock,
        )
        .unwrap();
    }
}

#[tokio::test]
async fn removing_a_space_needs_the_person_and_forgets_the_repository() {
    let home = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let fx = with_home(state.path(), home.path()).await;
    let key = person_key(&fx, home.path()).await;
    let (_dir, shop) = folder("shop");
    fx.call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    let body = || Some(json!({"folder": shop}));

    // The token alone is not the person.
    let (status, _) = fx.call("POST", "/api/repos/remove", body()).await;
    assert_ne!(status, StatusCode::NO_CONTENT);
    assert_eq!(fx.service.registry().list().len(), 1);

    let (status, out) = fx
        .call_with_header(
            "POST",
            "/api/repos/remove",
            body(),
            ("x-shprd-user-key", &key),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{out}");
    assert!(fx.service.registry().list().is_empty());
    // Nothing on disk was deleted.
    assert!(Path::new(&shop).is_dir());
    // Removing it twice is a plain not-found.
    let (status, _) = fx
        .call_with_header(
            "POST",
            "/api/repos/remove",
            body(),
            ("x-shprd-user-key", &key),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_space_with_an_unfinished_task_is_refused_by_name_and_a_finished_one_goes() {
    let home = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let fx = with_home(state.path(), home.path()).await;
    let key = person_key(&fx, home.path()).await;
    let (_dir, shop) = folder("shop");
    add_task(&shop, "T1", false);
    fx.call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    let remove = || {
        fx.call_with_header(
            "POST",
            "/api/repos/remove",
            Some(json!({"folder": shop})),
            ("x-shprd-user-key", &key),
        )
    };
    let (status, out) = remove().await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out.to_string().contains("T1"), "names the task: {out}");
    assert_eq!(fx.service.registry().list().len(), 1, "nothing was removed");

    add_task(&shop, "T2", true);
    // T1 is still open: still refused. Drop it by finishing a fresh repo instead.
    let (status, _) = remove().await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_dir2, done) = folder("done");
    add_task(&done, "T9", true);
    fx.call("POST", "/api/repos", Some(json!({"folder": done})))
        .await;
    let (status, out) = fx
        .call_with_header(
            "POST",
            "/api/repos/remove",
            Some(json!({"folder": done})),
            ("x-shprd-user-key", &key),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{out}");
}

#[tokio::test]
async fn a_removed_space_stays_removed_after_a_restart_until_it_is_added_again() {
    let home = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (_dir, shop) = folder("shop");
    {
        let fx = with_home(state.path(), home.path()).await;
        let key = person_key(&fx, home.path()).await;
        fx.call("POST", "/api/repos", Some(json!({"folder": shop})))
            .await;
        let (status, _) = fx
            .call_with_header(
                "POST",
                "/api/repos/remove",
                Some(json!({"folder": shop})),
                ("x-shprd-user-key", &key),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    // A new service on the same state: the layout still lists the folder.
    let fx = with_home(state.path(), home.path()).await;
    let registry = fx.service.registry();
    registry.sync(&[shop.clone().into()]);
    assert!(
        registry.list().is_empty(),
        "a layout does not bring it back"
    );
    // Adding it by hand (+ / New space, which says `restore`) does.
    let (status, _) = fx
        .call(
            "POST",
            "/api/repos",
            Some(json!({"folder": shop, "restore": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(registry.list().len(), 1);
    registry.sync(&[shop.clone().into()]);
    assert_eq!(registry.list().len(), 1, "and it stays once added again");
}

/// SHP-28: a space the window dropped (its last tab closed) is retired by the
/// layout sync, not removed by the person: it is not on the removed list, so New
/// space for the same folder serves it again with no flag, and a layout that lists
/// it keeps it.
#[tokio::test]
async fn a_space_the_window_dropped_is_offered_again_without_the_restore_flag() {
    let home = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (_dir, shop) = folder("shop");
    // The space has a run with a finished task (an unfinished one would keep the
    // space served), so there is data to keep.
    add_task(&shop, "T1", true);
    let log_path = Path::new(&shop).join(".shprd").join("events.jsonl");
    let log_before = std::fs::read(&log_path).unwrap();
    assert!(!log_before.is_empty());
    let fx = with_home(state.path(), home.path()).await;
    let registry = fx.service.registry();
    registry.sync(&[shop.clone().into()]);
    assert_eq!(registry.list().len(), 1);
    // The window drops the space with its last tab: the layout no longer lists it.
    registry.sync(&[]);
    assert!(registry.list().is_empty(), "the dropped space is retired");
    assert!(
        !state
            .path()
            .join("shprd")
            .join("removed-repos.json")
            .exists(),
        "a dropped space is not a removed one"
    );
    // New space for the folder: a plain add, as the dialog sends it first.
    let (status, body) = fx
        .call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(registry.list().len(), 1);
    registry.sync(&[shop.clone().into()]);
    assert_eq!(
        registry.list().len(),
        1,
        "and a layout that lists it keeps it"
    );
    // Its run, task and log are intact: the log file is byte-for-byte as it was,
    // and the served view still lists the task.
    assert_eq!(
        std::fs::read(&log_path).unwrap(),
        log_before,
        "dropping and re-adding never touches the run's log"
    );
    let (status, all) = fx.call("GET", "/api/live-agents", None).await;
    assert_eq!(status, StatusCode::OK, "{all}");
    let typed: shprd_server::dto::LiveAgentsDto = serde_json::from_value(all).unwrap();
    let view = typed.repos[0].view.as_ref().expect("the run is read again");
    let log_text = String::from_utf8(log_before).unwrap();
    assert!(log_text.contains("RunStarted") || log_text.contains("run_started"));
    assert!(log_text.contains("T1"), "the log keeps the task's events");
    assert_eq!(view.tasks.len(), 1, "the task is still there");
    assert_eq!(view.tasks[0].id, "T1");
}

#[tokio::test]
async fn one_read_lists_every_repositorys_space_and_a_held_version_answers_304() {
    let fx = fixture().await;
    let (_a, shop) = folder("shop");
    let (_b, blog) = folder("blog");
    for path in [&shop, &blog] {
        let (status, body) = fx
            .call("POST", "/api/repos", Some(json!({"folder": path})))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    let (status, all) = fx.call("GET", "/api/live-agents", None).await;
    assert_eq!(status, StatusCode::OK, "{all}");
    let mut spaces: Vec<String> = all["repos"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|repo| repo["view"]["spaces"].as_array().unwrap().clone())
        .map(|space| space["id"].as_str().unwrap().to_string())
        .collect();
    spaces.sort();
    assert_eq!(spaces, ["sp-blog", "sp-shop"]);

    // The version the answer carries, sent back, gets no body.
    let version = all["version"].as_str().unwrap().to_string();
    let (status, none) = fx
        .call("GET", &format!("/api/live-agents?since={version}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert_eq!(none, Value::Null);
}

#[tokio::test]
async fn a_slow_repository_is_marked_stale_and_does_not_hold_up_the_others() {
    let fx = fixture().await;
    let (_a, shop) = folder("shop");
    let (_b, blog) = folder("blog");
    for path in [&shop, &blog] {
        fx.call("POST", "/api/repos", Some(json!({"folder": path})))
            .await;
    }
    // Both boards built once, so each has a last board.
    let (_, first) = fx.call("GET", "/api/live-agents", None).await;
    assert!(
        first["repos"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["stale"] == false),
        "{first}"
    );
    // Hold the shop's build, and move its log so the cached board is not fresh.
    let roots = fx.service.registry().list();
    let held_root = roots.iter().find(|r| r.root.contains("shop")).unwrap();
    let _held = shprd_server::api::hold_board_build(Path::new(&held_root.root)).await;
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let started = std::time::Instant::now();
    let (status, all) = fx.call("GET", "/api/live-agents", None).await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "waited for the held repository: {:?}",
        started.elapsed()
    );
    let repos = all["repos"].as_array().unwrap();
    assert_eq!(repos.len(), 2, "{all}");
    for repo in repos {
        let is_shop = repo["view"]["spaces"][0]["id"] == "sp-shop";
        assert_eq!(repo["stale"], is_shop, "{repo}");
        assert!(repo["view"].is_object(), "the last board stays: {repo}");
    }
}

#[tokio::test]
async fn delete_repos_refuses_a_space_with_an_unfinished_task() {
    let fx = fixture().await;
    let (_dir, shop) = folder("shop");
    add_task(&shop, "T1", false);
    fx.call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    let (status, out) = fx
        .call("DELETE", "/api/repos", Some(json!({"folder": shop})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out.to_string().contains("T1"), "names the task: {out}");
    assert_eq!(fx.service.registry().list().len(), 1, "still served");

    let (_dir2, idle) = folder("idle");
    fx.call("POST", "/api/repos", Some(json!({"folder": idle})))
        .await;
    let (status, out) = fx
        .call("DELETE", "/api/repos", Some(json!({"folder": idle})))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{out}");
}

#[tokio::test]
async fn a_sync_does_not_retire_a_busy_space() {
    let fx = fixture().await;
    let (_a, busy) = folder("busy");
    let (_b, idle) = folder("idle");
    add_task(&busy, "T1", false);
    for path in [&busy, &idle] {
        fx.call("POST", "/api/repos", Some(json!({"folder": path})))
            .await;
    }
    let (status, _) = fx
        .call("PUT", "/api/repos", Some(json!({"folders": []})))
        .await;
    assert_eq!(status, StatusCode::OK);
    let left = fx.service.registry().list();
    assert_eq!(left.len(), 1, "only the idle space was retired");
    assert!(left[0].root.contains("busy"));
}

#[tokio::test]
async fn showing_a_removed_root_needs_the_restore_flag() {
    let home = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let fx = with_home(state.path(), home.path()).await;
    let key = person_key(&fx, home.path()).await;
    let (_dir, shop) = folder("shop");
    fx.call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    let (status, _) = fx
        .call_with_header(
            "POST",
            "/api/repos/remove",
            Some(json!({"folder": shop})),
            ("x-shprd-user-key", &key),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // A pane looking at the folder again does not undo the removal.
    let (status, _) = fx
        .call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a plain show is refused");
    let registry = fx.service.registry();
    // Before any sync: nothing registered, so no coordinator started.
    assert!(registry.list().is_empty(), "a plain show registers nothing");
    registry.sync(&[shop.clone().into()]);
    assert!(
        registry.list().is_empty(),
        "still removed after a plain show"
    );
    // The explicit flag restores it.
    fx.call(
        "POST",
        "/api/repos",
        Some(json!({"folder": shop, "restore": true})),
    )
    .await;
    registry.sync(&[shop.clone().into()]);
    assert_eq!(registry.list().len(), 1);
}

// ---- SHP-193: a service-wide notice reaches every repository's board ----

#[tokio::test]
async fn setting_the_first_password_puts_the_notice_on_every_repositorys_board() {
    let state = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let fx = with_home(state.path(), home.path()).await;
    let (_a, shop) = folder("shop");
    let (_b, blog) = folder("blog");
    for f in [&shop, &blog] {
        let (status, body) = fx
            .call("POST", "/api/repos", Some(json!({"folder": f})))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        add_task(f, "T1", false);
    }
    person_key(&fx, home.path()).await;
    for f in [&shop, &blog] {
        let log =
            std::fs::read_to_string(Path::new(f).join(".shprd").join("events.jsonl")).unwrap();
        assert!(
            log.contains("The login password was set from the desktop"),
            "{f} has no notice: {log}"
        );
    }
}

#[tokio::test]
async fn first_password_with_no_run_reaches_the_board() {
    let state = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let fx = with_home(state.path(), home.path()).await;
    let (_a, shop) = folder("shop");
    let (status, body) = fx
        .call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // No run was ever started in this repository.
    person_key(&fx, home.path()).await;
    let path = Path::new(&shop).join(".shprd").join("events.jsonl");
    let read = shprd_core::log::EventLog::read_all(&path).unwrap();
    let state = shprd_core::state::RunState::fold(&read.events).expect("a notice-only log folds");
    assert!(state.run.is_none());
    let snap = shprd_server::snapshot::snapshot(&state, 0);
    assert!(
        snap.needs
            .iter()
            .any(|n| n.task.is_none() && n.body.contains("The login password was set")),
        "the board draws no notice: {:?}",
        snap.needs.iter().map(|n| &n.body).collect::<Vec<_>>()
    );
}

/// Raises an open question on `id`, which the person (not the coordinator) answers.
fn raise_question(root: &str, id: &str) {
    use shprd_core::event::{Actor, EventKind};
    use shprd_core::log::{EventLog, SystemClock};
    let mut log = EventLog::open(&Path::new(root).join(".shprd").join("events.jsonl")).unwrap();
    log.append(
        Actor::Human,
        EventKind::AskRaised {
            task: id.into(),
            ask: "a1".into(),
            ask_kind: shprd_core::ask::AskKind::Question,
            text: "shprd test: which colour?".into(),
            options: vec![],
            created_at_ms: 1,
            expires_at_ms: None,
        },
        &SystemClock,
    )
    .unwrap();
}

#[tokio::test]
async fn live_agents_is_typed_with_repo_id_counts_and_stale() {
    let fx = fixture().await;
    let (_a, shop) = folder("shop");
    let (_b, blog) = folder("blog");
    add_task(&shop, "T1", false);
    raise_question(&shop, "T1");
    add_task(&blog, "T2", false);
    for path in [&shop, &blog] {
        fx.call("POST", "/api/repos", Some(json!({"folder": path})))
            .await;
    }
    let (status, all) = fx.call("GET", "/api/live-agents", None).await;
    assert_eq!(status, StatusCode::OK, "{all}");
    // It reads back as the typed DTO the web generates its type from.
    let typed: shprd_server::dto::LiveAgentsDto = serde_json::from_value(all.clone()).unwrap();
    assert_eq!(typed.repos.len(), 2);
    let roots = fx.service.registry().list();
    for repo in &typed.repos {
        let info = roots.iter().find(|r| r.id == repo.repo).unwrap();
        let view = repo.view.as_ref().unwrap();
        let space = &view.spaces[0];
        assert_eq!(space.repo, info.id, "the key the web uses for ?repo=");
        assert!(!space.stale && !repo.stale);
        let (name, task, for_you) = if info.root.ends_with("shop") {
            ("shop", "T1", 1)
        } else {
            ("blog", "T2", 0)
        };
        assert_eq!(space.name, name);
        assert_eq!(space.branch, "integration/m1", "no git: the run's branch");
        assert_eq!(space.needs_you, for_you, "{repo:?}");
        assert_eq!(space.working, 0);
        let row = view.tasks.iter().find(|t| t.id == task).unwrap();
        assert_eq!(row.derived.for_you, for_you == 1, "{row:?}");
    }
    let shop_view = typed
        .repos
        .iter()
        .find(|r| {
            roots
                .iter()
                .any(|i| i.id == r.repo && i.root.ends_with("shop"))
        })
        .unwrap();
    assert_eq!(
        shop_view.view.as_ref().unwrap().tasks[0].derived.status,
        shprd_server::dto::DerivedStatusDto::NeedsYou
    );
}

#[tokio::test]
async fn live_agents_marks_a_repository_not_read_as_stale_on_its_space() {
    let fx = fixture().await;
    let (_a, shop) = folder("shop");
    fx.call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    fx.call("GET", "/api/live-agents", None).await;
    let roots = fx.service.registry().list();
    let _held = shprd_server::api::hold_board_build(Path::new(&roots[0].root)).await;
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let (_, all) = fx.call("GET", "/api/live-agents", None).await;
    let typed: shprd_server::dto::LiveAgentsDto = serde_json::from_value(all).unwrap();
    assert!(typed.repos[0].stale);
    assert!(typed.repos[0].view.as_ref().unwrap().spaces[0].stale);
}

#[tokio::test]
async fn live_agents_answers_304_to_since_and_to_if_none_match() {
    let fx = fixture().await;
    let (_a, shop) = folder("shop");
    fx.call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    let (_, first) = fx.call("GET", "/api/live-agents", None).await;
    let version = first["version"].as_str().unwrap().to_string();
    let (status, body) = fx
        .call("GET", &format!("/api/live-agents?since={version}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert_eq!(body, Value::Null);
    let (status, _) = fx.call("GET", "/api/live-agents?since=nope", None).await;
    assert_eq!(status, StatusCode::OK, "a version that moved gets the body");
}

#[tokio::test]
async fn repos_carry_a_display_name_and_the_current_branch() {
    let fx = fixture().await;
    let (_a, shop) = folder("shop");
    for args in [
        &["init", "-q", "-b", "feature/x"][..],
        &[
            "-c",
            "user.name=shprd test",
            "-c",
            "user.email=t@example.test",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "shprd test",
        ][..],
    ] {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(&shop)
            .status()
            .unwrap();
        assert!(ok.success());
    }
    fx.call("POST", "/api/repos", Some(json!({"folder": shop})))
        .await;
    let (status, out) = fx.call("GET", "/api/repos", None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let typed: shprd_server::dto::ReposDto = serde_json::from_value(out).unwrap();
    assert_eq!(typed.repos[0].name, "shop");
    assert_eq!(typed.repos[0].branch, "feature/x");
}

/// Starts a run in `folder` with one task and one question of the given options.
fn seed_question(folder: &str, ask: &str, options: &[&str], expires_at_ms: u64) {
    use shprd_core::ask::{Ask, AskKind, AskQueue};
    use shprd_core::event::{Actor, EventKind};
    use shprd_core::log::{EventLog, SystemClock};
    let root = Path::new(folder);
    let mut log = EventLog::open(&root.join(".shprd").join("events.jsonl")).unwrap();
    let agent = Actor::Agent {
        id: "claude".into(),
    };
    let options: Vec<String> = options.iter().map(|o| o.to_string()).collect();
    let kinds = [
        EventKind::RunStarted {
            run_id: "r1".into(),
            repo: folder.to_string(),
            base_branch: "main".into(),
            integration_branch: "integration/m1".into(),
        },
        EventKind::TaskAdded {
            task: "T1".into(),
            title: "a task".into(),
            scope: vec![],
            acceptance: vec!["it works".into()],
            tags: Vec::new(),
            skills: Vec::new(),
            deps: Vec::new(),
        },
        EventKind::AskRaised {
            task: "T1".into(),
            ask: ask.into(),
            ask_kind: AskKind::Question,
            text: "which?".into(),
            options: options.clone(),
            created_at_ms: 1,
            expires_at_ms: Some(expires_at_ms),
        },
    ];
    for kind in kinds {
        log.append(agent.clone(), kind, &SystemClock).unwrap();
    }
    AskQueue::for_repo(root)
        .raise(
            &Ask::new(ask, "T1", AskKind::Question, "which?", 1)
                .with_options(options)
                .expires_at(expires_at_ms),
        )
        .unwrap();
}

#[tokio::test]
async fn an_answer_goes_to_the_repository_it_names_and_each_refusal_is_plain() {
    use shprd_core::ask::AskQueue;
    let fx = fixture().await;
    let (_a, first) = folder("first");
    let (_b, second) = folder("second");
    let far = u64::MAX / 2;
    // The very same task and ask ids in both repositories.
    seed_question(&first, "q.1", &["alpha", "beta"], far);
    seed_question(&second, "q.1", &["alpha", "beta"], far);
    seed_question(&second, "q.old", &["alpha"], 2);
    fx.call("POST", "/api/repos", Some(json!({"folder": first})))
        .await;
    fx.call("POST", "/api/repos", Some(json!({"folder": second})))
        .await;
    let enc = |p: &str| p.replace('/', "%2F");
    let answer = |repo: String, ask: &str, text: &str| {
        let body = json!({"task": "T1", "ask": ask, "answer": text});
        (format!("/api/asks/answer?repo={repo}"), body)
    };

    // Typed text that is not a choice: 400 naming the choices, nothing stored.
    let (uri, body) = answer(enc(&second), "q.1", "something else");
    let (status, reply) = fx.call("POST", &uri, Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert!(reply.to_string().contains("alpha"), "{reply}");
    assert!(
        AskQueue::for_repo(Path::new(&second))
            .answer_of("T1", "q.1")
            .unwrap()
            .is_none()
    );

    // An expired ask: refused (403/409 class), nothing stored.
    let (uri, body) = answer(enc(&second), "q.old", "alpha");
    let (status, reply) = fx.call("POST", &uri, Some(body)).await;
    assert!(
        status.is_client_error() && status != StatusCode::NOT_FOUND,
        "{status} {reply}"
    );
    assert!(reply.to_string().contains("expired"), "{reply}");

    // An unregistered repository: 404 naming it, never the first repository.
    let (uri, body) = answer(enc("/nowhere"), "q.1", "alpha");
    let (status, reply) = fx.call("POST", &uri, Some(body)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");

    // No ?repo= with two served: 400, nothing stored anywhere.
    let (_, body) = answer(String::new(), "q.1", "alpha");
    let (status, _) = fx.call("POST", "/api/asks/answer", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The right answer to the second repository: stored there, not in the first.
    let (uri, body) = answer(enc(&second), "q.1", "beta");
    let (status, reply) = fx.call("POST", &uri, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let stored = AskQueue::for_repo(Path::new(&second))
        .answer_of("T1", "q.1")
        .unwrap();
    assert_eq!(stored.map(|a| a.text), Some("beta".to_string()));
    assert!(
        AskQueue::for_repo(Path::new(&first))
            .answer_of("T1", "q.1")
            .unwrap()
            .is_none()
    );
    let logged = |folder: &str| {
        std::fs::read_to_string(Path::new(folder).join(".shprd").join("events.jsonl"))
            .unwrap()
            .matches("AskAnswered")
            .count()
            + std::fs::read_to_string(Path::new(folder).join(".shprd").join("events.jsonl"))
                .unwrap()
                .matches("ask_answered")
                .count()
    };
    assert_eq!(logged(&second), 1, "the second log records the answer");
    assert_eq!(logged(&first), 0, "the first log is untouched");
}

/// A gate a test closes to hold `root_of` calls (as a slow git would) until it opens it.
#[derive(Debug, Default)]
struct Gate {
    closed: std::sync::Mutex<bool>,
    opened: std::sync::Condvar,
}

impl Gate {
    fn set_closed(&self, closed: bool) {
        *self.closed.lock().unwrap() = closed;
        self.opened.notify_all();
    }

    fn wait_open(&self) {
        let mut closed = self.closed.lock().unwrap();
        while *closed {
            closed = self.opened.wait(closed).unwrap();
        }
    }
}

/// A factory whose `root_of` counts its calls and waits while its gate is closed.
#[derive(Debug)]
struct Slow(Arc<std::sync::atomic::AtomicUsize>, Arc<Gate>);

impl RepoFactory for Slow {
    fn root_of(&self, folder: &Path) -> PathBuf {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.1.wait_open();
        folder
            .ancestors()
            .find(|dir| dir.join(".git").exists())
            .unwrap_or(folder)
            .to_path_buf()
    }

    fn build(
        &self,
        _root: &Path,
        _folder: &Path,
        _hub: shprd_server::hub::Hub,
        _dir: &Path,
    ) -> Result<RepoParts, String> {
        Ok(RepoParts::default())
    }
}

/// A folder that is a repository, as far as the stat-only cache check can see.
fn repo_folder(name: &str) -> (tempfile::TempDir, String) {
    let (dir, text) = folder(name);
    std::fs::create_dir(Path::new(&text).join(".git")).unwrap();
    (dir, text)
}

async fn slow_service(calls: &Arc<std::sync::atomic::AtomicUsize>) -> (tempfile::TempDir, Service) {
    gated_service(calls, &Arc::new(Gate::default())).await
}

async fn gated_service(
    calls: &Arc<std::sync::atomic::AtomicUsize>,
    gate: &Arc<Gate>,
) -> (tempfile::TempDir, Service) {
    let state = tempfile::tempdir().unwrap();
    let service = Service::start(Config::service(
        state.path().join("shprd"),
        Arc::new(Slow(Arc::clone(calls), Arc::clone(gate))),
    ))
    .await
    .expect("the service starts");
    (state, service)
}

#[tokio::test]
async fn a_repeat_register_is_a_map_read_with_no_git_call() {
    // SHP-46: the second register of a folder never reaches the factory's git call.
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_state, service) = slow_service(&calls).await;
    let (_dir, shop) = repo_folder("shop");
    let registry = service.registry();
    let first = registry.register_folder(Path::new(&shop), false).unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let again = registry.register_folder(Path::new(&shop), false).unwrap();
    assert_eq!(again, first);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn eight_parallel_repeat_registers_do_not_queue() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = Arc::new(Gate::default());
    let (_state, service) = gated_service(&calls, &gate).await;
    let (_dir, shop) = repo_folder("shop");
    let (_other_dir, other) = repo_folder("other");
    let registry = service.registry().clone();
    registry.register_folder(Path::new(&shop), false).unwrap();
    // A first register of another folder is stuck in the factory's git call.
    gate.set_closed(true);
    let stuck = {
        let registry = registry.clone();
        std::thread::spawn(move || registry.register_folder(Path::new(&other), false).unwrap())
    };
    while calls.load(std::sync::atomic::Ordering::SeqCst) < 2 {
        std::thread::yield_now();
    }
    // Repeat registers of the known folder still finish while it is stuck.
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let registry = registry.clone();
            let shop = shop.clone();
            std::thread::spawn(move || registry.register_folder(Path::new(&shop), false).unwrap())
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    gate.set_closed(false);
    stuck.join().unwrap();
}

#[tokio::test]
async fn a_moved_folder_is_registered_under_the_lock_again() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_state, service) = slow_service(&calls).await;
    let (dir, shop) = repo_folder("shop");
    let registry = service.registry();
    let old = registry.register_folder(Path::new(&shop), false).unwrap();
    let moved = dir.path().join("moved");
    std::fs::rename(&shop, &moved).unwrap();
    // The old path is gone: refused, not answered from the cache.
    assert!(registry.register_folder(Path::new(&shop), false).is_err());
    let new = registry.register_folder(&moved, false).unwrap();
    assert_ne!(new.id, old.id);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    // A repository dropped from the registry is built again, not served stale.
    assert!(registry.unregister(&new.id));
    let back = registry.register_folder(&moved, false).unwrap();
    assert_eq!(back.id, new.id);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_folder_that_became_its_own_repository_is_resolved_again() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_state, service) = slow_service(&calls).await;
    let (_dir, shop) = repo_folder("shop");
    let sub = Path::new(&shop).join("sub");
    std::fs::create_dir(&sub).unwrap();
    let registry = service.registry();
    registry.register_folder(&sub, false).unwrap();
    registry.register_folder(&sub, false).unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    // A repository started in place below the old one: resolved afresh.
    std::fs::create_dir(sub.join(".git")).unwrap();
    registry.register_folder(&sub, false).unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_folder_replaced_in_place_is_resolved_again() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_state, service) = slow_service(&calls).await;
    let (dir, shop) = repo_folder("shop");
    let registry = service.registry();
    registry.register_folder(Path::new(&shop), false).unwrap();
    // The path is swapped for a link to another place.
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::remove_dir_all(&shop).unwrap();
    std::os::unix::fs::symlink(&other, &shop).unwrap();
    std::fs::create_dir(other.join(".git")).unwrap();
    let again = registry.register_folder(Path::new(&shop), false).unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(again.root.ends_with("shop") || !again.id.is_empty());
}

#[tokio::test]
async fn a_repository_reinitialised_in_place_is_resolved_again() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (_state, service) = slow_service(&calls).await;
    let (_dir, shop) = repo_folder("shop");
    let git = Path::new(&shop).join(".git");
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let registry = service.registry();
    registry.register_folder(Path::new(&shop), false).unwrap();
    registry.register_folder(Path::new(&shop), false).unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    // The metadata is deleted and made again: same path, a different repository.
    // The old one is kept alive so the new directory cannot reuse its inode.
    let old = Path::new(&shop).join("old-git");
    std::fs::rename(&git, &old).unwrap();
    std::fs::create_dir(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    registry.register_folder(Path::new(&shop), false).unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    // A `.git` swapped for a file (a linked worktree) is a change too.
    std::fs::remove_dir_all(&git).unwrap();
    std::fs::write(&git, "gitdir: /elsewhere\n").unwrap();
    registry.register_folder(Path::new(&shop), false).unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
}
