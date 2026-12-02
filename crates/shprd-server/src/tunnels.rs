//! The tunnel routes: `GET /api/tunnels`, `POST /api/tunnels/start` and
//! `POST /api/tunnels/stop`.
//!
//! They are thin over [`shprd_remote::tunnel::TunnelManager`], which holds every
//! rule that matters — the password a public tunnel needs, one tunnel at a time,
//! the allowlist that follows it — so the CLI and a page get the same answers
//! whichever door they came by. What is added here is the part that is about
//! the request:
//!
//! * **start needs a fresh password** through the session door, like every
//!   destructive action: a stolen cookie must not be able to put this machine
//!   on a new public address (the loopback token is exempt, as everywhere);
//! * **nothing in a reply or a log is an address except the reply to the person
//!   who is signed in**, and the log never is.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use axum::Extension;
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use shprd_remote::Door;
use shprd_remote::dto::{TunnelProviderDto, TunnelStartRequest, TunnelStatusDto};
use shprd_remote::tunnel::{
    PROVIDERS, Provider, StartRequest, TunnelError, WebFile, trusted_login,
};

use crate::api::AppState;
use crate::auth;
use crate::dto::ErrorCode;
use crate::error::ApiReject;
use crate::remote::reject;

/// The tunnel as it stands, for a client that is signed in.
pub(crate) fn status(state: &AppState, headers: &HeaderMap) -> TunnelStatusDto {
    let file = state.tunnels.file();
    let tailnet_user = trusted_login(
        state.tunnels.edge().as_ref(),
        auth::host_of(headers),
        auth::header_str(
            headers,
            axum::http::HeaderName::from_static("tailscale-user-login"),
        ),
    );
    dto(state, file, state.tunnels.starting(), tailnet_user)
}

/// The wire shape of a record plus what the page needs around it.
fn dto(
    state: &AppState,
    file: WebFile,
    starting: bool,
    tailnet_user: Option<String>,
) -> TunnelStatusDto {
    // A password file that cannot be read is "not set" here: the page must not
    // offer a public tunnel the manager would refuse.
    let password_set = state.remote.password().is_set().unwrap_or(false);
    let (default_provider, _) = crate::settings::tunnel_defaults(state);
    TunnelStatusDto {
        on: file.on,
        starting,
        provider: file.provider,
        link: file.link,
        qr_svg: file.qr_svg,
        why: file.why,
        at: file.at,
        version: file.version,
        password_set,
        default_provider: default_provider.word().to_owned(),
        providers: PROVIDERS
            .into_iter()
            .map(|provider| TunnelProviderDto {
                id: provider.word().to_owned(),
                public_internet: provider.public_internet(),
            })
            .collect(),
        tailnet_user,
    }
}

/// `GET /api/tunnels`: whether a tunnel is up, where, and what could be started.
pub(crate) async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Json<TunnelStatusDto> {
    Json(status(&state, &headers))
}

/// `POST /api/tunnels/start`: start one tunnel, or say why not.
///
/// The provider and its options are the body's, or the `web.*` settings' where
/// the body says nothing. It answers once the tunnel is up or has failed, which
/// can take most of a minute for a provider that has to reach its edge.
pub(crate) async fn start(
    State(state): State<AppState>,
    Extension(door): Extension<Door>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<TunnelStatusDto>, ApiReject> {
    state.remote.require_fresh(&door).map_err(reject)?;
    // An empty body means "the settings' defaults"; a body that is not the
    // request is a 400, never silently the defaults.
    let body: TunnelStartRequest = if body.is_empty() {
        TunnelStartRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|err| {
            ApiReject::bad_request(format!("the body is not a tunnel start request: {err}"))
        })?
    };
    let (default_provider, mut options) = crate::settings::tunnel_defaults(&state);
    let provider = match body.provider.as_deref() {
        Some(word) => Provider::parse(word).ok_or_else(|| {
            ApiReject::bad_request(format!(
                "{word:?} is not a tunnel provider; use one of {}",
                PROVIDERS.map(Provider::word).join(", ")
            ))
        })?,
        None => default_provider,
    };
    if let Some(stable) = body.stable {
        options.stable = stable;
    }
    // A tunnel on the public internet opened over the bearer token carries the
    // person's proof, as Accept does: a process holding only the token must not
    // be able to put this machine on a public address (NS8). A session already
    // proved itself through the fresh rule above.
    let from_token = matches!(door, Door::Token);
    // With no password set the manager refuses a public tunnel in its own words,
    // so the proof is asked only when there is a second factor to check.
    if from_token && provider.public_internet() && state.remote.password().is_set_closed() {
        crate::remote::require_person(&state, &headers).await?;
    }
    let local = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, state.port));
    let file = state
        .tunnels
        .start(
            StartRequest {
                provider,
                options: options.clone(),
            },
            local,
        )
        .await
        .map_err(tunnel_reject)?;
    Resume::remember(&state.state_dir, provider, &options);
    if from_token {
        crate::remote::notify(
            &state,
            format!(
                "A {} tunnel was started from the desktop (the local token door), at {}",
                provider.word(),
                crate::remote::clock_text(std::time::SystemTime::now())
            ),
        );
    }
    let tailnet_user = None;
    Ok(Json(dto(&state, file, false, tailnet_user)))
}

/// What a service needs to put the tunnel back after a restart: the provider
/// and the options it was started with. Written when the person starts a tunnel,
/// removed when they stop it; a shutdown leaves it, so a self-update's restart
/// does not end remote access.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct Resume {
    provider: String,
    stable: bool,
    cloudflared_name: String,
    cloudflared_host: String,
}

impl Resume {
    fn path(state_dir: &std::path::Path) -> std::path::PathBuf {
        state_dir.join("tunnel-resume.json")
    }

    fn remember(
        state_dir: &std::path::Path,
        provider: Provider,
        options: &shprd_remote::tunnel::Options,
    ) {
        let this = Self {
            provider: provider.word().to_owned(),
            stable: options.stable,
            cloudflared_name: options.cloudflared_name.clone(),
            cloudflared_host: options.cloudflared_host.clone(),
        };
        // Private and whole: a reader never sees half a file, and the file says
        // which provider this machine opens to the internet (NS32).
        let written = serde_json::to_vec(&this)
            .map_err(|err| err.to_string())
            .and_then(|bytes| {
                shprd_remote::write_private_atomic(&Self::path(state_dir), &bytes)
                    .map_err(|err| err.to_string())
            });
        if let Err(why) = written {
            tracing::warn!(%why, "could not record that the tunnel was on");
        }
    }

    fn forget(state_dir: &std::path::Path) {
        let _ = std::fs::remove_file(Self::path(state_dir));
    }

    fn read(state_dir: &std::path::Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(Self::path(state_dir)).ok()?).ok()
    }
}

/// The file the self-update helper writes (a unix time in seconds) just before
/// it stops the service to replace its binary, and removes once the new one
/// answers. It is the one reason a tunnel may come back unasked.
const RESTARTING: &str = "restarting";

/// How old the restart mark may be for a tunnel to come back after it.
const RESTART_MARK_MAX_AGE_SECS: u64 = 180;

/// Whether the self-update helper is restarting the service right now.
fn restarting(state_dir: &std::path::Path) -> bool {
    let Ok(text) = std::fs::read_to_string(state_dir.join(RESTARTING)) else {
        return false;
    };
    let Ok(at) = text.trim().parse::<u64>() else {
        return false;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    now.saturating_sub(at) <= RESTART_MARK_MAX_AGE_SECS
}

/// What the service does with the resume file as it stops: a tunnel that is
/// still up comes back only after the self-update's restart; a clean stop on
/// any other day, or a tunnel that already ended, forgets it (NS7), so no start
/// opens a public tunnel nobody asked for.
pub(crate) fn settle_on_shutdown(state: &AppState) {
    if !state.tunnels.file().on || !restarting(&state.state_dir) {
        Resume::forget(&state.state_dir);
    }
}

/// How many times a resume tries, and how long it waits between tries.
const RESUME_TRIES: u32 = 3;
const RESUME_PAUSE: std::time::Duration = std::time::Duration::from_secs(5);

/// Starts the tunnel again when the last service had one up and was replaced by
/// the self-update's restart. Any other start forgets the file and opens nothing.
/// A failed start is tried again a few times; a failure is recorded in `web.json`
/// by the manager, as for any start. A tunnel that comes back says so on the
/// board (without its address: the log never holds one), because a quick tunnel
/// returns on a new one.
pub(crate) async fn resume(state: &AppState) {
    let Some(was) = Resume::read(&state.state_dir) else {
        return;
    };
    if !restarting(&state.state_dir) {
        tracing::info!("not putting the tunnel back: this start is not a self-update's restart");
        Resume::forget(&state.state_dir);
        return;
    }
    let Some(provider) = Provider::parse(&was.provider) else {
        Resume::forget(&state.state_dir);
        return;
    };
    let options = shprd_remote::tunnel::Options {
        stable: was.stable,
        cloudflared_name: was.cloudflared_name,
        cloudflared_host: was.cloudflared_host,
    };
    let local = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, state.port));
    for attempt in 1..=RESUME_TRIES {
        match state
            .tunnels
            .start(
                StartRequest {
                    provider,
                    options: options.clone(),
                },
                local,
            )
            .await
        {
            Ok(_) => {
                tracing::info!("the tunnel was started again after the restart");
                notify_resumed(state, provider);
                return;
            }
            Err(err) => {
                tracing::warn!(%err, attempt, "the tunnel could not be started again");
                if attempt < RESUME_TRIES {
                    tokio::time::sleep(RESUME_PAUSE).await;
                }
            }
        }
    }
    // Out of tries: it is not remembered any longer, so it does not come back
    // on some later start nobody expects.
    Resume::forget(&state.state_dir);
}

/// Tells the person on the board that the tunnel is up again, so a new link
/// (a quick tunnel's) is looked for in Settings.
fn notify_resumed(state: &AppState, provider: Provider) {
    crate::remote::notify(
        state,
        format!(
            "The {} tunnel was started again after shprd restarted. Its link may have changed: open Settings > Remote to read it.",
            provider.word()
        ),
    );
}

/// `POST /api/tunnels/stop`: stop the tunnel. Stopping when none is up is fine.
pub(crate) async fn stop(
    State(state): State<AppState>,
) -> Result<Json<TunnelStatusDto>, ApiReject> {
    Resume::forget(&state.state_dir);
    let file = state
        .tunnels
        .stop(Some("stopped on request"))
        .await
        .map_err(tunnel_reject)?;
    Ok(Json(dto(&state, file, false, None)))
}

/// A tunnel refusal as an HTTP answer.
///
/// A rule or a setup problem is `409` with the words the CLI prints; a provider
/// that ran and failed is `502`, because the service is fine and the thing it
/// reached for is not.
pub(crate) fn tunnel_reject(err: TunnelError) -> ApiReject {
    match err {
        TunnelError::Failed(message) => {
            ApiReject::new(StatusCode::BAD_GATEWAY, ErrorCode::Internal, message)
        }
        other => ApiReject::refused(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    /// NS7: only a fresh restart mark brings a tunnel back.
    #[test]
    fn only_a_fresh_restart_mark_lets_the_tunnel_come_back() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!restarting(dir.path()), "no mark");
        std::fs::write(dir.path().join(RESTARTING), now().to_string()).unwrap();
        assert!(restarting(dir.path()), "a fresh mark");
        std::fs::write(dir.path().join(RESTARTING), (now() - 3600).to_string()).unwrap();
        assert!(!restarting(dir.path()), "a mark from an hour ago");
        std::fs::write(dir.path().join(RESTARTING), "1").unwrap();
        assert!(!restarting(dir.path()), "an old stamp");
    }

    #[test]
    fn the_resume_file_is_private_whole_and_forgettable() {
        let dir = tempfile::tempdir().unwrap();
        let options = shprd_remote::tunnel::Options::default();
        Resume::remember(dir.path(), Provider::CloudflaredQuick, &options);
        let read = Resume::read(dir.path()).expect("written");
        assert_eq!(read.provider, Provider::CloudflaredQuick.word());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(Resume::path(dir.path()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        Resume::forget(dir.path());
        assert!(Resume::read(dir.path()).is_none());
    }
}
