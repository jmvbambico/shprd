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

/// `GET /api/password`: whether a login password is set, and whether the accept
/// grant the request carries (`X-Shprd-Grant`) is still live, for the desktop's
/// Settings to say "Unlocked" or not. The answer is two bare yes-or-nos.
pub(crate) async fn password_state(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let set = state.remote.password().is_set().unwrap_or(true);
    let grant = headers
        .get("x-shprd-grant")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // Settings opened by an Accept popup asks about that popup's pairing (its hash).
    let pair = headers
        .get("x-shprd-pair")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let unlocked = state.remote.grant_ok(grant)
        || (set && !pair.is_empty() && state.remote.grants().has_hash(pair, state.remote.now()));
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "set": set, "unlocked": unlocked })),
    )
        .into_response()
}

/// The answer that hands the desktop an accept grant: the secret, once, and how
/// many seconds it lasts. It is `no-store`, and nothing here logs it.
fn grant_reply(grant: &shprd_remote::Grant, now: u64) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "ok": true,
            "grant": grant.secret,
            "expires_in": grant.until.saturating_sub(now),
        })),
    )
        .into_response()
}

/// `POST /api/password/lock`: Settings' Lock ends its own grant and the pairing of
/// the Accept popup that opened it. Body `{grant?, pair?}`. It needs no password:
/// it only takes a right away.
pub(crate) async fn password_lock(
    State(state): State<AppState>,
    Json(body): Json<serde_json::Value>,
) -> Json<serde_json::Value> {
    let text = |key: &str| {
        body.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    state.remote.grants().revoke(&text("grant"), &text("pair"));
    Json(serde_json::json!({ "ok": true }))
}

/// `POST /api/password/unlock`: the desktop's Settings trades the login password
/// for an accept grant, over the token door only.
///
/// Body `{password, pair?}`: `pair` is the SHA-256 of a secret the Accept popup
/// that opened Settings keeps in memory, which becomes a grant too, so that
/// popup's Accept goes straight through. A wrong or missing password is one plain refusal, counted
/// against the same per-address limit as a sign-in, so a process holding only the
/// bearer token cannot guess at speed. The grant lasts twelve hours at most and
/// ends when the service stops or the password changes.
pub(crate) async fn password_unlock(
    State(state): State<AppState>,
    Extension(door): Extension<Door>,
    Json(body): Json<serde_json::Value>,
) -> Result<Response, ApiReject> {
    if !matches!(door, Door::Token) {
        return Err(ApiReject::refused(
            "the desktop is unlocked in its own Settings, not a browser",
        ));
    }
    let password = body
        .get("password")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    // The Accept popup that opened Settings: the hash of the secret it holds.
    let pair = body.get("pair").and_then(serde_json::Value::as_str);
    let grant = state.remote.unlock(&password, pair).await.map_err(reject)?;
    Ok(grant_reply(&grant, state.remote.now()))
}

/// `POST /api/password`: the desktop's Settings sets, changes or clears the web
/// password, over the token door only.
///
/// Body `{password, current?}` sets it; `{clear: true, current}` removes it. With
/// no password yet, no `current` is needed; with one, `current` must be right, so
/// a process holding only the bearer token can never replace the second factor
/// Accept asks for. A session (a browser) is refused. The answer is `{ok}` and
/// never carries a password; nothing here logs one. Changing or clearing ends
/// every session, as `shprd web password set` does.
pub(crate) async fn password_write(
    State(state): State<AppState>,
    Extension(door): Extension<Door>,
    Json(body): Json<serde_json::Value>,
) -> Result<Response, ApiReject> {
    if !matches!(door, Door::Token) {
        return Err(ApiReject::refused(
            "the login password is set in the desktop's Settings, not a browser",
        ));
    }
    let text = |key: &str| {
        body.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    // The Accept popup that opened Settings: the hash of the secret it holds.
    let pair = body
        .get("pair")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let store = state.remote.password().clone();
    let had = store.is_set().unwrap_or(true);
    if had {
        let current = text("current");
        if current.is_empty() || !store.verify(&current).await.unwrap_or(false) {
            return Err(ApiReject::refused(
                "the current password is needed to change or clear it, and that one is not right",
            ));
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
    // A grant stands for the password it was given for: a change or a clear ends them all.
    state.remote.grants().revoke_all();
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
    let body = format!(
        "The login password was {what} from the desktop (the local token door), at {}",
        clock_text(std::time::SystemTime::now())
    );
    match crate::ledger::commit(
        &state.repo,
        &state.actor,
        shprd_core::event::EventKind::Escalated {
            task: None,
            body,
            default_action: "none".to_string(),
        },
    ) {
        Ok(event) => state.hub.publish(event.seq),
        Err(err) => tracing::warn!(%err, "could not post the login password notice"),
    }
    // A set or a change was typed by the person in Settings: the desktop is unlocked
    // for Accept at once, with a fresh grant. A clear leaves nothing to unlock.
    if clear {
        return Ok(Json(serde_json::json!({ "ok": true })).into_response());
    }
    let grant = state.remote.issue_grant().map_err(reject)?;
    if let Some(hash) = pair {
        state.remote.grants().pair(&hash, state.remote.now());
    }
    Ok(grant_reply(&grant, state.remote.now()))
}

/// `YYYY-MM-DD HH:MM UTC` for `time`, with no calendar crate: civil date from days
/// since the epoch (Howard Hinnant's algorithm).
fn clock_text(time: std::time::SystemTime) -> String {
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
