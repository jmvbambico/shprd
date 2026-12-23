//! The tunnel routes, driven through the router with a fake provider.
//!
//! A fake provider stands in for cloudflared and friends, so what is proven here
//! is the wiring: the fail-closed rule reaches the route, the `Host` allowlist
//! follows the tunnel through the real gate, a stale session cannot start one,
//! and `Tailscale-User-Login` is believed from Tailscale serve and nothing else.
//! Nothing starts a real tunnel and nothing reads a real state directory.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use shprd_core::event::Actor;
use shprd_core::log::Clock;
use shprd_remote::PasswordStore;
use shprd_remote::tunnel::{
    BoxFuture, Options, Provider, PublicEndpoint, Tunnel, TunnelError, TunnelFactory, TunnelState,
};
use shprd_server::App;
use tempfile::TempDir;
use tower::ServiceExt;

const PORT: u16 = 18_081;
const HOST: &str = "127.0.0.1:18081";
const ORIGIN: &str = "http://127.0.0.1:18081";
const PASSWORD: &str = "a long enough password";
const QUICK: &str = "fake-words-here.trycloudflare.com";
const TAILNET: &str = "studio.tail1234.ts.net";
const LAN: &str = "192.168.1.20:18081";

#[derive(Debug, Default)]
struct FakeClock(AtomicU64);

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// A provider that comes up at a fixed name and goes down when told.
#[derive(Debug)]
struct Fakes;

struct Fake(Provider);

impl Tunnel for Fake {
    fn provider(&self) -> Provider {
        self.0
    }
    fn version(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { Some("fake 1".to_owned()) })
    }
    fn start(&mut self, _: SocketAddr) -> BoxFuture<'_, Result<PublicEndpoint, TunnelError>> {
        let url = match self.0 {
            Provider::Tailscale => format!("https://{TAILNET}/shprd/"),
            Provider::Local => format!("http://{LAN}"),
            _ => format!("https://{QUICK}"),
        };
        let provider = self.0;
        Box::pin(async move { Ok(PublicEndpoint::new(&url, provider).unwrap()) })
    }
    fn status(&mut self) -> BoxFuture<'_, TunnelState> {
        Box::pin(async { TunnelState::Starting })
    }
    fn stop(&mut self) -> BoxFuture<'_, Result<(), TunnelError>> {
        Box::pin(async { Ok(()) })
    }
}

impl TunnelFactory for Fakes {
    fn create(&self, provider: Provider, _: &Options) -> Result<Box<dyn Tunnel>, TunnelError> {
        Ok(Box::new(Fake(provider)))
    }
}

struct Fixture {
    app: App,
    token: String,
    state: TempDir,
    _repo: TempDir,
    clock: Arc<FakeClock>,
}

impl Fixture {
    fn new() -> Self {
        let repo = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock(AtomicU64::new(1_700_000_000_000)));
        let app = App::prepare(repo.path(), PORT, &Actor::Human, state.path(), None)
            .unwrap()
            .with_clock(clock.clone())
            .with_tunnel_factory(Arc::new(Fakes));
        let token = std::fs::read_to_string(app.info().token_path)
            .unwrap()
            .trim()
            .to_string();
        Self {
            app,
            token,
            state,
            _repo: repo,
            clock,
        }
    }

    fn with_password(self) -> Self {
        PasswordStore::new(self.state.path())
            .set_with_cost(PASSWORD, 8, 1, 1)
            .unwrap();
        self
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, Value, Option<String>) {
        let response = self.app.router().oneshot(request).await.unwrap();
        let status = response.status();
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body, cookie)
    }

    fn token_get(&self, uri: &str, host: &str) -> Request<Body> {
        Request::builder()
            .uri(uri)
            .header(header::HOST, host)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .body(Body::empty())
            .unwrap()
    }

    fn token_post(&self, uri: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN)
            .header("x-shprd", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            // The person's proof, which a public tunnel start over the token needs
            // once a password is set (NS8); with none set it is not read.
            .header("x-shprd-password", PASSWORD)
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    /// A start over the bearer token with no proof of the person.
    fn token_post_without_proof(&self, uri: &str, body: Value) -> Request<Body> {
        let mut request = self.token_post(uri, body);
        request.headers_mut().remove("x-shprd-password");
        request
    }

    fn cookie_post(&self, uri: &str, cookie: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN)
            .header("x-shprd", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, cookie)
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn login(&self) -> String {
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/login")
            .header(header::HOST, HOST)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"password": PASSWORD}).to_string()))
            .unwrap();
        let (status, _, cookie) = self.send(request).await;
        assert_eq!(status, StatusCode::OK);
        let id = cookie
            .unwrap()
            .split(';')
            .next()
            .and_then(|pair| pair.split_once('='))
            .map(|(_, value)| value.to_owned())
            .unwrap();
        format!("shprd={id}")
    }

    /// What a stranger at `host` with no credential is told.
    async fn stranger(&self, host: &str) -> StatusCode {
        let request = Request::builder()
            .uri("/api/state")
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap();
        self.send(request).await.0
    }
}

#[tokio::test]
async fn the_routes_are_behind_the_gate() {
    let fixture = Fixture::new().with_password();
    for (method, uri) in [
        (Method::GET, "/api/tunnels"),
        (Method::POST, "/api/tunnels/start"),
        (Method::POST, "/api/tunnels/stop"),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap();
        let (status, _, _) = fixture.send(request).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

#[tokio::test]
async fn the_status_says_what_could_be_started_and_that_nothing_is() {
    let fixture = Fixture::new();
    let (status, body, _) = fixture.send(fixture.token_get("/api/tunnels", HOST)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["on"], json!(false));
    assert_eq!(body["password_set"], json!(false));
    assert_eq!(body["default_provider"], json!("local"));
    let providers: Vec<(&str, bool, bool)> = body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["id"].as_str().unwrap(),
                p["public_internet"].as_bool().unwrap(),
                p["needs_password"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        providers,
        [
            ("local", false, true),
            ("cloudflared", true, true),
            ("ngrok", true, true),
            ("tailscale", false, false),
            ("tunnl", true, true)
        ]
    );
}

#[tokio::test]
async fn a_public_tunnel_is_refused_without_a_password_and_nothing_is_allowed() {
    let fixture = Fixture::new();
    let (status, body, _) = fixture
        .send(fixture.token_post("/api/tunnels/start", json!({"provider": "cloudflared"})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("refused"));
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("no login password"),
        "{body}"
    );
    assert_eq!(
        fixture.stranger(QUICK).await,
        StatusCode::MISDIRECTED_REQUEST
    );
    let (_, status, _) = fixture.send(fixture.token_get("/api/tunnels", HOST)).await;
    assert_eq!(status["on"], json!(false));
    assert!(status["why"].as_str().unwrap().contains("password"));
}

#[tokio::test]
async fn start_allows_the_tunnels_host_and_stop_closes_it_again() {
    let fixture = Fixture::new().with_password();
    // Before: an unknown Host is a 421, not a 401.
    assert_eq!(
        fixture.stranger(QUICK).await,
        StatusCode::MISDIRECTED_REQUEST
    );

    let (status, body, _) = fixture
        .send(fixture.token_post("/api/tunnels/start", json!({"provider": "cloudflared"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["on"], json!(true));
    assert_eq!(body["link"], json!(format!("https://{QUICK}")));
    assert!(body["qr_svg"].as_str().unwrap().contains("<svg"));
    assert_eq!(body["version"], json!("fake 1"));

    // During: the host reaches the gate and is told to sign in.
    assert_eq!(fixture.stranger(QUICK).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        fixture.stranger("other.trycloudflare.com").await,
        StatusCode::MISDIRECTED_REQUEST
    );
    // web.json is on and private.
    let file = shprd_remote::tunnel::WebFile::read(fixture.state.path());
    assert!(file.on);

    let (status, body, _) = fixture
        .send(fixture.token_post("/api/tunnels/stop", json!({})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["on"], json!(false));
    // After: closed again.
    assert_eq!(
        fixture.stranger(QUICK).await,
        StatusCode::MISDIRECTED_REQUEST
    );
    assert!(!shprd_remote::tunnel::WebFile::read(fixture.state.path()).on);
}

#[tokio::test]
async fn a_second_start_is_refused_while_one_is_up() {
    let fixture = Fixture::new().with_password();
    let start = || fixture.token_post("/api/tunnels/start", json!({"provider": "cloudflared"}));
    assert_eq!(fixture.send(start()).await.0, StatusCode::OK);
    let (status, body, _) = fixture.send(start()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["message"].as_str().unwrap().contains("already"));
    fixture
        .send(fixture.token_post("/api/tunnels/stop", json!({})))
        .await;
}

#[tokio::test]
async fn an_unknown_provider_is_a_bad_request() {
    let fixture = Fixture::new().with_password();
    let (status, body, _) = fixture
        .send(fixture.token_post("/api/tunnels/start", json!({"provider": "carrier-pigeon"})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn a_stale_session_cannot_start_a_tunnel_but_a_fresh_one_can() {
    let fixture = Fixture::new().with_password();
    let cookie = fixture.login().await;
    fixture
        .clock
        .0
        .fetch_add(5 * 60 * 1000 + 1000, Ordering::SeqCst);
    let (status, body, _) = fixture
        .send(fixture.cookie_post(
            "/api/tunnels/start",
            &cookie,
            json!({"provider": "cloudflared"}),
        ))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], json!("reauth"));
    assert_eq!(
        fixture.stranger(QUICK).await,
        StatusCode::MISDIRECTED_REQUEST
    );

    // The password again refreshes the session, and then it can.
    let again = Request::builder()
        .method(Method::POST)
        .uri("/api/login")
        .header(header::HOST, HOST)
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"password": PASSWORD}).to_string()))
        .unwrap();
    assert_eq!(fixture.send(again).await.0, StatusCode::OK);
    let (status, body, _) = fixture
        .send(fixture.cookie_post(
            "/api/tunnels/start",
            &cookie,
            json!({"provider": "cloudflared"}),
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    fixture
        .send(fixture.token_post("/api/tunnels/stop", json!({})))
        .await;
}

#[tokio::test]
async fn tailscale_runs_without_a_password_and_its_login_header_is_believed_only_there() {
    let fixture = Fixture::new();
    let (status, body, _) = fixture
        .send(fixture.token_post("/api/tunnels/start", json!({"provider": "tailscale"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["on"], json!(true));
    // A session minted at the terminal (the password is set after the start,
    // as tailscale needs none to run).
    PasswordStore::new(fixture.state.path())
        .set_with_cost(PASSWORD, 8, 1, 1)
        .unwrap();
    let session = fixture.login().await;
    let session = session.replace("shprd=", "__Host-shprd=");

    let with_login = |host: &str| {
        Request::builder()
            .uri("/api/tunnels")
            .header(header::HOST, host)
            .header(header::AUTHORIZATION, format!("Bearer {}", fixture.token))
            .header("tailscale-user-login", "person@example.com")
            .body(Body::empty())
            .unwrap()
    };
    // The bearer token is the loopback door only: over the tailnet's host it
    // opens nothing.
    let (status, _, _) = fixture.send(with_login(TAILNET)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // A session through tailscale serve's own host: the header is believed.
    let (status, body, _) = fixture
        .send(
            Request::builder()
                .uri("/api/tunnels")
                .header(header::HOST, TAILNET)
                .header(header::COOKIE, &session)
                .header("tailscale-user-login", "person@example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tailnet_user"], json!("person@example.com"));
    // From loopback, the same header is just text.
    let (_, body, _) = fixture.send(with_login(HOST)).await;
    assert!(body.get("tailnet_user").is_none(), "{body}");
    fixture
        .send(fixture.token_post("/api/tunnels/stop", json!({})))
        .await;

    // With a public tunnel up instead, it is never believed.
    fixture
        .send(fixture.token_post("/api/tunnels/start", json!({"provider": "cloudflared"})))
        .await;
    let (_, body, _) = fixture.send(with_login(QUICK)).await;
    assert!(body.get("tailnet_user").is_none(), "{body}");
    fixture
        .send(fixture.token_post("/api/tunnels/stop", json!({})))
        .await;
}

#[tokio::test]
async fn x_forwarded_for_never_changes_who_the_peer_is() {
    // Ten wrong passwords with ten different forwarded addresses still count as
    // one peer: the sixth is the per-address block.
    let fixture = Fixture::new().with_password();
    let mut statuses = Vec::new();
    for n in 0..8 {
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/login")
            .header(header::HOST, HOST)
            .header("x-forwarded-for", format!("203.0.113.{n}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"password": "wrong wrong wrong"}).to_string(),
            ))
            .unwrap();
        statuses.push(fixture.send(request).await.0);
    }
    assert_eq!(statuses[0], StatusCode::UNAUTHORIZED);
    assert_eq!(
        statuses.last(),
        Some(&StatusCode::TOO_MANY_REQUESTS),
        "{statuses:?}"
    );
}

#[tokio::test]
async fn a_login_through_the_tunnel_gets_the_secure_cookie_and_one_on_loopback_does_not() {
    let fixture = Fixture::new().with_password();
    fixture
        .send(fixture.token_post("/api/tunnels/start", json!({"provider": "cloudflared"})))
        .await;
    let login = |host: &str| {
        Request::builder()
            .method(Method::POST)
            .uri("/api/login")
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"password": PASSWORD}).to_string()))
            .unwrap()
    };
    // Every tunnel serves https at its edge whatever the loopback leg is, so a
    // request under the tunnel's host gets the `__Host-` and `Secure` form.
    let (status, _, cookie) = fixture.send(login(QUICK)).await;
    assert_eq!(status, StatusCode::OK);
    let cookie = cookie.unwrap();
    assert!(cookie.starts_with("__Host-shprd="), "{cookie}");
    assert!(cookie.contains("; Secure"), "{cookie}");
    assert!(
        cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"),
        "{cookie}"
    );
    // On loopback http a browser would drop a Secure cookie, so it is plain.
    let (_, _, cookie) = fixture.send(login(HOST)).await;
    let cookie = cookie.unwrap();
    assert!(cookie.starts_with("shprd="), "{cookie}");
    assert!(!cookie.contains("Secure"), "{cookie}");
    fixture
        .send(fixture.token_post("/api/tunnels/stop", json!({})))
        .await;
}

#[tokio::test]
async fn a_malformed_start_body_is_a_bad_request_not_the_defaults() {
    let fixture = Fixture::new().with_password();
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/tunnels/start")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, ORIGIN)
        .header("x-shprd", "1")
        .header(header::AUTHORIZATION, format!("Bearer {}", fixture.token))
        .body(Body::from("{not json"))
        .unwrap();
    assert_eq!(fixture.send(request).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        fixture.stranger(QUICK).await,
        StatusCode::MISDIRECTED_REQUEST
    );
}

/// A login at `host` from a client the edge calls `client`, with `password`.
fn login_from(
    host: &str,
    client: Option<&str>,
    password: &str,
    cookie: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/api/login")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(client) = client {
        builder = builder.header("x-forwarded-for", client);
    }
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    builder
        .body(Body::from(json!({"password": password}).to_string()))
        .unwrap()
}

/// A fixture with the password set and an ngrok tunnel up at [`QUICK`].
async fn with_ngrok_up() -> Fixture {
    let fixture = Fixture::new().with_password();
    let (status, body, _) = fixture
        .send(fixture.token_post("/api/tunnels/start", json!({"provider": "ngrok"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    fixture
}

#[tokio::test]
async fn over_the_tunnel_each_visitor_has_their_own_login_limit() {
    let fixture = with_ngrok_up().await;
    // A guesser, five wrong passwords: the sixth is a rate limit.
    for _ in 0..5 {
        let (status, _, _) = fixture
            .send(login_from(
                QUICK,
                Some("203.0.113.1"),
                "a wrong long password",
                None,
            ))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, body, _) = fixture
        .send(login_from(QUICK, Some("203.0.113.1"), PASSWORD, None))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    let message = body["message"].as_str().unwrap();
    assert!(
        message.contains("too many") && message.contains("try again in"),
        "{message}"
    );
    assert!(!message.contains("did not work"), "{message}");

    // The owner, from another address, is not locked out by it.
    let (status, body, cookie) = fixture
        .send(login_from(QUICK, Some("198.51.100.7"), PASSWORD, None))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(cookie.is_some());
}

#[tokio::test]
async fn the_rightmost_forwarded_address_is_the_edges_not_the_visitors() {
    let fixture = with_ngrok_up().await;
    // The visitor writes a fresh address on the left each time; the edge's entry
    // on the right is always the same one.
    for n in 0..5 {
        let claimed = format!("6.6.6.{n}, 203.0.113.1");
        let (status, _, _) = fixture
            .send(login_from(
                QUICK,
                Some(&claimed),
                "a wrong long password",
                None,
            ))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _, _) = fixture
        .send(login_from(
            QUICK,
            Some("6.6.6.9, 203.0.113.1"),
            PASSWORD,
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_spoofed_header_on_a_direct_request_changes_nothing() {
    let fixture = with_ngrok_up().await;
    for n in 0..5 {
        let claimed = format!("203.0.113.{n}");
        let (status, _, _) = fixture
            .send(login_from(
                HOST,
                Some(&claimed),
                "a wrong long password",
                None,
            ))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    // A sixth, "from" yet another address: still the one loopback bucket.
    let (status, _, _) = fixture
        .send(login_from(HOST, Some("198.51.100.99"), PASSWORD, None))
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn right_logins_never_count_against_anyone() {
    let fixture = with_ngrok_up().await;
    // Wrong passwords first, so the address has failures to forget.
    for _ in 0..3 {
        let (status, _, _) = fixture
            .send(login_from(
                QUICK,
                Some("203.0.113.1"),
                "a wrong long password",
                None,
            ))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _, cookie) = fixture
        .send(login_from(QUICK, Some("203.0.113.1"), PASSWORD, None))
        .await;
    assert_eq!(status, StatusCode::OK);
    let id = cookie.unwrap().split(';').next().unwrap().to_owned();
    // Many more right logins than the limit (they refresh the session).
    for _ in 0..12 {
        let (status, body, _) = fixture
            .send(login_from(QUICK, Some("203.0.113.1"), PASSWORD, Some(&id)))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    // The right logins counted for nothing: of the five wrong ones an address
    // may make, three are used, so two more are allowed.
    for _ in 0..2 {
        let (status, _, _) = fixture
            .send(login_from(
                QUICK,
                Some("203.0.113.1"),
                "a wrong long password",
                None,
            ))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn health_shows_its_id_to_loopback_and_hides_it_over_the_tunnel() {
    let fixture = with_ngrok_up().await;
    let health = |host: &str, forwarded: bool| {
        let mut builder = Request::builder()
            .uri("/api/health")
            .header(header::HOST, host);
        if forwarded {
            builder = builder.header("x-forwarded-for", "203.0.113.1");
        }
        builder.body(Body::empty()).unwrap()
    };
    let (status, body, _) = fixture.send(health(HOST, false)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["id"].is_string(), "loopback gets the id: {body}");

    let (status, body, _) = fixture.send(health(QUICK, true)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], json!(true));
    assert!(body.get("id").is_none(), "the tunnel does not: {body}");

    // A loopback name carrying the headers an edge adds is not a local caller.
    let (_, body, _) = fixture.send(health(HOST, true)).await;
    assert!(body.get("id").is_none(), "{body}");
}

/// NS8: with a password set, a public tunnel opened over the bearer token alone
/// is refused; with the person's proof it opens, and the board is told.
#[tokio::test]
async fn a_public_tunnel_over_the_token_needs_the_persons_proof() {
    let fixture = Fixture::new().with_password();
    let start = json!({"provider": "cloudflared"});
    let (status, _, _) = fixture
        .send(fixture.token_post_without_proof("/api/tunnels/start", start.clone()))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no proof");
    let (status, body, _) = fixture
        .send(fixture.token_post("/api/tunnels/start", start))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// NS8, no-password branch: with no password set a public tunnel is refused over
/// the token whatever proof is sent, by the manager's own rule.
#[tokio::test]
async fn a_public_tunnel_over_the_token_is_refused_while_no_password_is_set() {
    let fixture = Fixture::new();
    let start = json!({"provider": "cloudflared"});
    for request in [
        fixture.token_post("/api/tunnels/start", start.clone()),
        fixture.token_post_without_proof("/api/tunnels/start", start.clone()),
    ] {
        let (status, body, _) = fixture.send(request).await;
        assert!(!status.is_success(), "no tunnel without a password: {body}");
        assert!(
            body.to_string().contains("no login password"),
            "the refusal says why: {body}"
        );
    }
}

/// The default provider: the local network address is refused without a
/// password, and with one it is an http link and QR code of that address whose
/// login cookie a browser can keep over plain http.
#[tokio::test]
async fn the_local_address_needs_the_password_and_gives_an_http_link_and_a_plain_cookie() {
    let fixture = Fixture::new();
    let (status, body, _) = fixture
        .send(fixture.token_post("/api/tunnels/start", json!({"provider": "local"})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("no login password"),
        "{body}"
    );
    assert_eq!(fixture.stranger(LAN).await, StatusCode::MISDIRECTED_REQUEST);

    let fixture = fixture.with_password();
    // No provider named: the default is the local address.
    let (status, body, _) = fixture
        .send(fixture.token_post("/api/tunnels/start", json!({})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider"], json!("local"));
    assert_eq!(body["link"], json!(format!("http://{LAN}")));
    assert!(body["qr_svg"].as_str().unwrap().contains("<svg"));
    assert_eq!(fixture.stranger(LAN).await, StatusCode::UNAUTHORIZED);

    let login = Request::builder()
        .method(Method::POST)
        .uri("/api/login")
        .header(header::HOST, LAN)
        .header(header::ORIGIN, format!("http://{LAN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"password": PASSWORD}).to_string()))
        .unwrap();
    let (status, _, cookie) = fixture.send(login).await;
    assert_eq!(status, StatusCode::OK);
    let cookie = cookie.unwrap();
    assert!(cookie.starts_with("shprd="), "{cookie}");
    assert!(!cookie.contains("Secure"), "{cookie}");
    fixture
        .send(fixture.token_post("/api/tunnels/stop", json!({})))
        .await;
    assert_eq!(fixture.stranger(LAN).await, StatusCode::MISDIRECTED_REQUEST);
}
