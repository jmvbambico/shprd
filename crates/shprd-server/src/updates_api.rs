//! The updates routes: `GET /api/updates` and `POST /api/updates/check`.
//!
//! Both answer [`UpdatesDto`]. The check route is the one write a web session
//! may make on this page: it only asks GitHub, it starts nothing.

use shprd_api::dto::UpdatesDto;
use shprd_core::log::{Clock, SystemClock};

use crate::api::AppState;
use crate::error::ApiReject;
use crate::updates;

/// `GET /api/updates`: what the last check found. A service built without an
/// updater answers its own version and no check.
pub(crate) fn read(state: &AppState) -> UpdatesDto {
    match &state.updates {
        Some(updater) => updater.view(&state.state_dir, state.home.as_deref()),
        None => updates::view(
            &state.version,
            None,
            updates::auto_on(state.home.as_deref()),
        ),
    }
}

/// `POST /api/updates/check`: asks GitHub now and answers the page.
pub(crate) fn check(state: &AppState) -> Result<UpdatesDto, ApiReject> {
    let updater = state.updates.as_ref().ok_or_else(|| {
        ApiReject::internal("this service was started without a way to check for updates")
    })?;
    updater.check_now(&state.state_dir, SystemClock.now_ms());
    Ok(read(state))
}
