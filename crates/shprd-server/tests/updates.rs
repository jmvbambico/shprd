//! The updates routes, driven through the router: what the page reads, Check
//! now, and who may set Auto-update. The release list is stubbed, so no test
//! asks GitHub.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use shprd_core::event::Actor;
use shprd_remote::PasswordStore;
use shprd_server::App;
use shprd_server::updates::{Install, Installer, Latest, Source, Updates};
use tempfile::TempDir;
use tower::ServiceExt;

const PORT: u16 = 18_081;
const HOST: &str = "127.0.0.1:18081";
const PASSWORD: &str = "a long enough password";

/// A release list that offers 0.2.0 over an installed 0.1.0, or fails.
struct Stub(Mutex<Result<String, String>>);

impl Source for Stub {
    fn releases(&self) -> Result<String, String> {
        self.0.lock().unwrap().clone()
    }
}

struct Idle;

impl Installer for Idle {
    fn install(&self) -> Install {
        Install::Other
    }
    fn upgrade(&self, _latest: &Latest) -> Result<(), String> {
        Err("not in a route test".to_owned())
    }
    fn restart(&self) {}
}

struct Fixture {
    app: App,
    token: String,
    stub: Arc<Stub>,
    state: TempDir,
    _repo: TempDir,
    _home: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let repo = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        std::fs::create_dir_all(repo.path().join(".shprd")).unwrap();
        let stub = Arc::new(Stub(Mutex::new(Ok(json!([
            {"tag_name": "v0.2.0", "prerelease": false, "draft": false},
            {"tag_name": "v0.1.0", "prerelease": false, "draft": false}
        ])
        .to_string()))));
        let updates = Updates::new("0.1.0", stub.clone(), Arc::new(Idle));
        let app = App::prepare(repo.path(), PORT, &Actor::Human, state.path(), None)
            .unwrap()
            .with_home(home.path().to_path_buf())
            .with_updates(updates);
        let token = std::fs::read_to_string(app.info().token_path)
            .unwrap()
            .trim()
            .to_string();
        Self {
            app,
            token,
            stub,
            state,
            _repo: repo,
            _home: home,
        }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        door: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, HOST);
        request = match door {
            Some(cookie) => request
                .header(header::COOKIE, cookie)
                .header(header::ORIGIN, format!("http://{HOST}")),
            None => request.header(header::AUTHORIZATION, format!("Bearer {}", self.token)),
        };
        if method != Method::GET {
            request = request
                .header("x-shprd", "1")
                .header(header::CONTENT_TYPE, "application/json");
        }
        let request = request
            .body(match body {
                Some(body) => Body::from(body.to_string()),
                None => Body::empty(),
            })
            .unwrap();
        let response = self.app.router().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }

    /// A browser session: the password is set and logged in with.
    async fn session(&self) -> String {
        PasswordStore::new(self.state.path())
            .set_with_cost(PASSWORD, 8, 1, 1)
            .unwrap();
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/login")
            .header(header::HOST, HOST)
            .header("x-shprd", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"password": PASSWORD}).to_string()))
            .unwrap();
        let response = self.app.router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        cookie.split(';').next().unwrap().to_string()
    }
}

#[tokio::test]
async fn before_any_check_the_page_has_the_version_and_nothing_else() {
    let fixture = Fixture::new();
    let (status, page) = fixture.send(Method::GET, "/api/updates", None, None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["installed"], "0.1.0");
    assert_eq!(page["available"], false);
    assert_eq!(page["auto"], false);
    assert!(page.get("check_ok").is_none(), "never checked: {page}");
}

#[tokio::test]
async fn check_now_finds_the_newer_release_and_its_notes() {
    let fixture = Fixture::new();
    let (status, page) = fixture
        .send(Method::POST, "/api/updates/check", Some(json!({})), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["latest"], "0.2.0");
    assert_eq!(page["available"], true);
    assert_eq!(page["check_ok"], true);
    assert_eq!(
        page["notes_url"],
        "https://github.com/jmvbambico/shprd/releases/tag/v0.2.0"
    );
    assert!(
        page["note"]
            .as_str()
            .unwrap()
            .contains("Auto-update is off")
    );
    // The page reads the same afterwards.
    let (_, again) = fixture.send(Method::GET, "/api/updates", None, None).await;
    assert_eq!(again["latest"], "0.2.0");
}

#[tokio::test]
async fn a_failed_check_says_so_and_is_not_up_to_date() {
    let fixture = Fixture::new();
    *fixture.stub.0.lock().unwrap() = Err("GitHub could not be reached".to_owned());
    let (status, page) = fixture
        .send(Method::POST, "/api/updates/check", Some(json!({})), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["check_ok"], false);
    assert_eq!(page["error"], "GitHub could not be reached");
    assert_eq!(page["available"], false);
    assert!(page.get("latest").is_none(), "{page}");
    assert!(page["checked_at_ms"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn auto_update_is_set_on_the_desktop_and_never_from_a_browser_session() {
    let fixture = Fixture::new();
    let cookie = fixture.session().await;
    let put = json!({"key": "updates.auto", "value": true});

    // A signed-in browser may read the page and press Check now…
    let (status, _) = fixture
        .send(Method::GET, "/api/updates", None, Some(&cookie))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = fixture
        .send(
            Method::POST,
            "/api/updates/check",
            Some(json!({})),
            Some(&cookie),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // …but not turn the switch: it starts a program on this machine.
    let (status, body) = fixture
        .send(
            Method::PUT,
            "/api/settings",
            Some(put.clone()),
            Some(&cookie),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let padded = json!({"key": " updates.auto ", "value": true});
    let (status, _) = fixture
        .send(Method::PUT, "/api/settings", Some(padded), Some(&cookie))
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "padding does not go round it"
    );
    let (_, page) = fixture.send(Method::GET, "/api/updates", None, None).await;
    assert_eq!(page["auto"], false, "nothing was written");

    // The desktop (the token door) turns it on, and the page reads it.
    let (status, body) = fixture
        .send(Method::PUT, "/api/settings", Some(put), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, page) = fixture.send(Method::GET, "/api/updates", None, None).await;
    assert_eq!(page["auto"], true);
}
