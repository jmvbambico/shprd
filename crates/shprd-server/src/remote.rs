//! The login routes: `POST /api/login`, `POST /api/logout`, `GET /api/session`.
//!
//! They are thin: the decision is [`shprd_remote::Gateway`], and this file turns
//! its answers into statuses, cookies and the DTOs the web app reads.
//!
//! Two things are deliberate and worth keeping:
//!
//! * **one failure message.** A wrong password, no password set at all and a
//!   session that is no longer valid answer with the same words, so a stranger
//!   learns nothing from trying;
//! * **no secrets in the answer.** The cookie carries the session id; nothing
//!   else in the response ever does, and no path here logs a password, a session
//!   id, a token or a tunnel URL.

use axum::Extension;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use shprd_remote::dto::{
    LoginFailure, LoginReply, LoginRequest, LogoutReply, SessionDto, SessionInfoDto, SessionListDto,
};
use shprd_remote::session::Revoked;
use shprd_remote::{Door, GateError, cookie};

use crate::api::AppState;
use crate::auth;
use crate::error::ApiReject;

/// The one line every failed login says.
///
/// It is the same for a wrong password, an absent password and an expired
/// session: there is one account, so the message leaks nothing, and the logs say
/// no more than the client.
pub const FAILURE: &str = "that password did not work";

/// The gate's refusal as an HTTP answer.
///
/// It is the one place a [`GateError`] turns into a status, so the decision
/// table stays a function and this stays a table.
pub(crate) fn reject(err: GateError) -> ApiReject {
    match err {
        GateError::WrongHost { host } => ApiReject::wrong_host(host.as_deref()),
        GateError::WrongOrigin { origin } => {
            ApiReject::cross_origin(origin.as_deref().unwrap_or(""))
        }
        GateError::MissingHeader => ApiReject::missing_header(),
        GateError::Unauthorized => ApiReject::unauthorized(),
        GateError::Reauth => ApiReject::reauth(),
        GateError::TooManyRequests { after_ms } => {
            ApiReject::too_many_requests(after_ms.div_ceil(1000).max(1))
        }
        GateError::Failed(reason) => ApiReject::internal(reason),
    }
}

/// `POST /api/login`: the password for a session, or a fresh one for an existing
/// session.
///
/// It is outside the gate — a login is how a session comes to exist — but the
/// `Host` check and the rate limits still apply, and it answers `no-store` so no
/// cache keeps the reply.
pub(crate) async fn login(
    State(state): State<AppState>,
    Extension(peer): Extension<auth::Peer>,
    headers: HeaderMap,
    Json(body): Json<LoginRequest>,
) -> Response {
    let host = auth::host_of(&headers);
    let user_agent = auth::header_str(&headers, header::USER_AGENT);
    let current = cookie::session_id(auth::header_str(&headers, header::COOKIE));
    match state
        .remote
        .login(
            peer.address,
            peer.local,
            &body.password,
            body.remember,
            user_agent,
            current,
        )
        .await
    {
        Ok(outcome) => {
            let now = state.remote.now();
            let reply = LoginReply {
                ok: true,
                session: shprd_remote::dto::SessionInfoDto::new(&outcome.record, now),
                refreshed: outcome.refreshed,
            };
            // The browser keeps a remembered device for as long as the server
            // keeps the session, and an ordinary one for its own idle window:
            // without a lifetime it dropped the cookie when it closed.
            let max_age = outcome.record.expires_at().saturating_sub(now);
            with_cookie(
                Json(reply).into_response(),
                cookie::set(&outcome.id, host, max_age),
            )
        }
        Err(GateError::Unauthorized) => failure(StatusCode::UNAUTHORIZED, None),
        Err(GateError::TooManyRequests { after_ms }) => failure(
            StatusCode::TOO_MANY_REQUESTS,
            Some(after_ms.div_ceil(1000).max(1)),
        ),
        Err(err) => reject(err).into_response(),
    }
}

/// `POST /api/logout`: ends the session the cookie names, and clears it.
pub(crate) async fn logout(
    State(state): State<AppState>,
    Extension(door): Extension<Door>,
    headers: HeaderMap,
) -> Response {
    let host = auth::host_of(&headers);
    let current = cookie::session_id(auth::header_str(&headers, header::COOKIE));
    // A gateway that cannot rewrite its session file is a logout that did not
    // happen, and pretending it did would leave a live session in a browser that
    // believes it is signed out.
    let revoked = match state.remote.logout(current) {
        Ok(revoked) => revoked,
        Err(err) => return reject(GateError::Failed(err.to_string())).into_response(),
    };
    let _ = door;
    with_cookie(
        Json(LogoutReply { ok: true, revoked }).into_response(),
        cookie::clear(host),
    )
}

/// `GET /api/session`: who is asking, through which door, and how fresh.
pub(crate) async fn session(
    State(state): State<AppState>,
    Extension(door): Extension<Door>,
) -> Response {
    // A password file that cannot be read is not "no password": the view says
    // one is set, and the login route is where the failure is shown, because
    // this answer must not tell a stranger anything about the file.
    let password_set = state.remote.password().is_set().unwrap_or(true);
    let view: SessionDto = state.remote.view(&door, password_set);
    ([(header::CACHE_CONTROL, "no-store")], Json(view)).into_response()
}

/// `GET /api/sessions`: every live session, with the one that asked marked.
///
/// Only short ids travel: the cookie value is never in an answer, so the list
/// cannot be replayed into a session.
pub(crate) async fn sessions(
    State(state): State<AppState>,
    Extension(door): Extension<Door>,
) -> Result<Response, ApiReject> {
    let now = state.remote.now();
    let records = state
        .remote
        .sessions()
        .list()
        .map_err(|err| reject(GateError::Failed(err.to_string())))?;
    let current = match &door {
        Door::Session(record) => Some(record.short_id().to_string()),
        Door::Token => None,
    };
    let list = SessionListDto {
        sessions: records
            .iter()
            .map(|record| SessionInfoDto::new(record, now))
            .collect(),
        current,
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(list)).into_response())
}

/// `DELETE /api/sessions/{id}`: signs one device out, by its short id.
///
/// It needs a fresh password through the session door, as every destructive
/// action does: a stolen cookie must not be able to sign the owner out of their
/// own devices. An id that names nothing is a `404`, and one that names more
/// than one session removes none of them.
pub(crate) async fn revoke(
    State(state): State<AppState>,
    Extension(door): Extension<Door>,
    Path(id): Path<String>,
) -> Result<Json<LogoutReply>, ApiReject> {
    state.remote.require_fresh(&door).map_err(reject)?;
    match state.remote.sessions().revoke_by_id(&id) {
        Ok(Revoked::Removed(_)) => Ok(Json(LogoutReply {
            ok: true,
            revoked: true,
        })),
        Ok(Revoked::Nothing) => Err(ApiReject::new(
            StatusCode::NOT_FOUND,
            crate::dto::ErrorCode::NotFound,
            "no session has that id",
        )),
        Ok(Revoked::Ambiguous(_)) => Err(ApiReject::bad_request(
            "that id names more than one session; give more of it",
        )),
        Err(err) => Err(reject(GateError::Failed(err.to_string()))),
    }
}

/// A refused login: one message, and a `Retry-After` when it was a rate limit
/// (whose message says the limit was hit instead).
fn failure(status: StatusCode, retry_after: Option<u64>) -> Response {
    // A rate limit says so and says when to come back: it is true of the
    // request whatever the password was, so it leaks nothing, and "that password
    // did not work" would send an owner who is locked out to retype a right one.
    let message = match retry_after {
        Some(after) => format!("too many sign-in attempts; try again in {after} seconds"),
        None => FAILURE.to_string(),
    };
    let mut response = (
        status,
        Json(LoginFailure {
            ok: false,
            message,
            retry_after,
        }),
    )
        .into_response();
    if let Some(after) = retry_after
        && let Ok(value) = HeaderValue::from_str(&after.to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Adds the session cookie to `response`, and makes it uncacheable.
fn with_cookie(mut response: Response, cookie: String) -> Response {
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The proof that the person, and not a process holding only the bearer token,
/// is behind a token-door request: the user key (`X-Shprd-User-Key`) or the
/// login password (`X-Shprd-Password`), which goes through the rate-limited
/// [`shprd_remote::Gateway::check_password`] so it is no guessing oracle (NS9).
/// Fail closed: with no password set, or an unreadable file, there is no second
/// factor and the answer is the reauth refusal.
pub(crate) async fn require_person(state: &AppState, headers: &HeaderMap) -> Result<(), ApiReject> {
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    if !state.remote.password().is_set_closed() {
        return Err(ApiReject::reauth());
    }
    let key = text("x-shprd-user-key");
    if !key.is_empty() && user_key(state).is_some_and(|k| k.matches(&key)) {
        return Ok(());
    }
    let given = text("x-shprd-password");
    if given.is_empty() {
        return Err(ApiReject::reauth());
    }
    match state.remote.check_password(&given).await {
        Ok(()) => Ok(()),
        Err(GateError::Unauthorized) => Err(ApiReject::reauth()),
        Err(other) => Err(reject(other)),
    }
}

/// [`require_person`] for Accept, Override and the run verbs (start, close, end, approve), which a click in the person's own
/// desktop window may also make with no login password: the desktop key
/// (`X-Shprd-Desktop-Key`) the service wrote for that window is enough. Anything
/// else falls to [`require_person`], so a bearer token alone still never lands or
/// overrides a task, and Accept from the web still needs the password.
pub(crate) async fn require_person_or_desktop(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(), ApiReject> {
    let given = headers
        .get("x-shprd-desktop-key")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !given.is_empty() && desktop_key(state).is_some_and(|k| k.matches(given)) {
        return Ok(());
    }
    require_person(state, headers).await
}

/// The desktop key file for this service's person, when it knows its home.
pub(crate) fn desktop_key(state: &AppState) -> Option<shprd_remote::UserKey> {
    state
        .home
        .as_deref()
        .map(|home| shprd_remote::UserKey::new(shprd_remote::desktop_key_file(home)))
}

/// Writes the desktop key when there is none (best effort: a failure leaves the
/// desktop to fall back to the login password).
pub(crate) fn ensure_desktop_key(home: &std::path::Path) {
    if let Err(err) = shprd_remote::UserKey::new(shprd_remote::desktop_key_file(home)).ensure() {
        tracing::warn!(%err, "could not write the desktop key");
    }
}

/// The user key file for this service's person, when it knows its home.
pub(crate) fn user_key(state: &AppState) -> Option<shprd_remote::UserKey> {
    state
        .home
        .as_deref()
        .map(|home| shprd_remote::UserKey::new(shprd_remote::user_key_file(home)))
}

/// `GET /api/password`: whether a login password is set, and whether the accept
/// key is in place, for the desktop's Settings. Two bare yes-or-nos; the key
/// itself is never in an answer. An unreadable password file fails closed, the
/// same as the Accept gate: `set` is false and `unreadable` carries the file's path.
pub(crate) async fn password_state(
    State(state): State<AppState>,
    Extension(door): Extension<Door>,
) -> Response {
    let store = state.remote.password();
    let set = store.is_set_closed();
    let key = set && user_key(&state).is_some_and(|key| key.exists());
    let mut body = serde_json::json!({ "set": set, "key": key });
    if store.state() == shprd_remote::PasswordState::Unreadable {
        body["unreadable"] = serde_json::json!(true);
        // The file's path is for the person at the desktop (the token door), not
        // for a browser session (NS32).
        if matches!(door, Door::Token) {
            body["path"] = serde_json::json!(store.path().display().to_string());
        }
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

/// `POST /api/password/unlock`: Settings' "enter it once" when a password is set
/// but no user key is in place (a key removed by hand, or a password set with
/// the CLI). Over the token door only.
///
/// Body `{password}`. A wrong or missing password is one plain refusal, counted
/// against the same per-address limit as a sign-in, so a process holding only the
/// bearer token cannot guess at speed. A right one writes the key if there is none.
pub(crate) async fn password_unlock(
    State(state): State<AppState>,
    Extension(door): Extension<Door>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiReject> {
    if !matches!(door, Door::Token) {
        return Err(ApiReject::refused(
            "the login password is entered in the desktop's Settings, not a browser",
        ));
    }
    let password = body
        .get("password")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    state
        .remote
        .check_password(&password)
        .await
        .map_err(reject)?;
    let key = user_key(&state)
        .ok_or_else(|| ApiReject::internal("this service does not know the person's home"))?;
    key.ensure()
        .map_err(|err| ApiReject::internal(err.to_string()))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `POST /api/password`: the desktop's Settings sets, changes or clears the web
/// password, over the token door only.
///
/// Body `{password, current?}` sets it; `{clear: true, current}` removes it. With
/// no password yet, no `current` is needed; with one, `current` must be right, so
/// a process holding only the bearer token can never replace the second factor
/// Accept asks for. A session (a browser) is refused. The answer is `{ok}` and
/// never carries a password or the key; nothing here logs either. A set or a change
/// writes a new user key, a clear removes it. Changing or clearing ends every
/// session, as `shprd web password set` does.
pub(crate) async fn password_write(
    State(state): State<AppState>,
    Extension(door): Extension<Door>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiReject> {
    let first_set = !state.remote.password().is_set_closed()
        && state.remote.password().state() != shprd_remote::PasswordState::Unreadable;
    let clearing = body
        .get("clear")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    // A browser may only set the very first password (the web Accept card's inline
    // field): with none set there is no credential for it to replace. Changing or
    // clearing one stays with the desktop's Settings.
    if !matches!(door, Door::Token) && !(first_set && !clearing) {
        return Err(ApiReject::refused(
            "the login password is changed in the desktop's Settings, not a browser",
        ));
    }
    let text = |key: &str| {
        body.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let store = state.remote.password().clone();
    // An unreadable file is neither set nor unset: the page offers no "Current"
    // box for it, so asking for one could never be answered. Say what is wrong
    // and where, and change nothing (ND16).
    if store.state() == shprd_remote::PasswordState::Unreadable {
        return Err(ApiReject::refused(format!(
            "the password file could not be read: fix or remove {} and try again",
            store.path().display()
        )));
    }
    let had = store.is_set().unwrap_or(true);
    if had {
        let current = text("current");
        // Through the rate-limited check: a process with only the token must not
        // guess the current password at argon2 speed (NS9).
        match state.remote.check_password(&current).await {
            Ok(()) => {}
            Err(GateError::Unauthorized) => {
                return Err(ApiReject::refused(
                    "the current password is needed to change or clear it, and that one is not right",
                ));
            }
            Err(other) => return Err(reject(other)),
        }
    }
    let clear = body
        .get("clear")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let password = text("password");
    // An empty or blank password is no password: refused before anything is written.
    if !clear && password.trim().is_empty() {
        return Err(ApiReject::bad_request("the password cannot be empty"));
    }
    // A password the rules refuse is turned away before the key is touched, so a
    // refused change leaves the person's key where it was (MD13).
    if !clear {
        shprd_remote::PasswordStore::check_rules(&password, None)
            .map_err(|refusal| ApiReject::bad_request(refusal.to_string()))?;
    }
    // The key goes next: a step that fails after this leaves no key, which is
    // recoverable ("enter it once"), and never a key from before the change that
    // still passes (NS23).
    let key = user_key(&state)
        .ok_or_else(|| ApiReject::internal("this service does not know the person's home"))?;
    key.remove()
        .map_err(|err| ApiReject::internal(err.to_string()))?;
    let result = tokio::task::spawn_blocking(move || {
        if clear {
            store.clear()
        } else {
            store.set(&password)
        }
    })
    .await
    .map_err(|err| ApiReject::internal(err.to_string()))?;
    result.map_err(|err| ApiReject::bad_request(err.to_string()))?;
    if had && let Err(err) = state.remote.sessions().revoke_all() {
        return Err(reject(GateError::Failed(err.to_string())));
    }
    // The user key stands for the password: a set or a change writes a new one, so
    // Accept and Override work in the desktop at once; a clear removes it.
    if !clear {
        key.renew()
            .map_err(|err| ApiReject::internal(err.to_string()))?;
    }
    // Every change is told to the person on the board, so a set they did not make is seen.
    // While no password is set the token door cannot tell the person from an agent, so the
    // first set is the one this notice matters most for. The notice carries no password.
    let what = if clear {
        "cleared"
    } else if had {
        "changed"
    } else {
        "set"
    };
    notify(
        &state,
        format!(
            "The login password was {what} from the desktop (the local token door), at {}",
            clock_text(std::time::SystemTime::now())
        ),
    );
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Posts a notice on the board (a run-wide escalation with no default action).
/// It never carries a password, a key or an address.
pub(crate) fn notify(state: &AppState, body: String) {
    // A service-wide notice goes on every registered repository's board; the
    // state's own repository is the fallback when none is registered.
    let mut targets = state.boards.states();
    if targets.is_empty() {
        targets.push(state.clone());
    }
    for target in targets {
        match crate::ledger::commit(
            &target.repo,
            &target.actor,
            shprd_core::event::EventKind::Escalated {
                task: None,
                body: body.clone(),
                default_action: "none".to_string(),
            },
        ) {
            Ok(event) => target.hub.publish(event.seq),
            Err(err) => tracing::warn!(%err, "could not post a notice"),
        }
    }
}

/// `YYYY-MM-DD HH:MM UTC` for `time`, with no calendar crate: civil date from days
/// since the epoch (Howard Hinnant's algorithm).
pub(crate) fn clock_text(time: std::time::SystemTime) -> String {
    let secs = time
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rem / 3600,
        (rem % 3600) / 60
    )
}

#[cfg(test)]
mod clock_tests {
    use super::clock_text;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn the_notice_time_reads_as_utc() {
        assert_eq!(clock_text(UNIX_EPOCH), "1970-01-01 00:00 UTC");
        assert_eq!(
            clock_text(UNIX_EPOCH + Duration::from_secs(4_102_444_800 + 3_661)),
            "2100-01-01 01:01 UTC"
        );
    }
}
