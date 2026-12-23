//! The settings routes: read every key with the layer it came from, write one.
//!
//! The service serves one repository, so a request needs no repository of its
//! own: the repository is this service's, and the person's settings are the ones
//! in their home directory. `GET /api/settings` answers
//! [`shprd_core::settings::Resolved`] as [`SettingsDto`]; `PUT /api/settings`
//! writes one key — the person's default, or `for_repo` this repository's entry
//! — and answers the settings as they now resolve.
//!
//! A write is checked exactly as `shprd settings set` checks it: the value is
//! checked against its key, the roles against the harness table, and a refused
//! write leaves the file alone. Only the refusals a write *introduces* count, so
//! a file someone else left broken does not block every other key. Reading never
//! refuses: a hand-written pair that would not work comes back in `problems`,
//! because the page has to be able to show the broken line.
//!
//! A role is never stored unchecked: without a harness table, `PUT` of a role
//! key is refused rather than accepted silently, and a read says in
//! `not_checked` that this service could not check the roles at all.

use axum::body::Bytes;
use shprd_agents::roles::{Checked, Checker, Review};
use shprd_core::config::MergePolicy;
use shprd_core::settings::{Key, Loaded, Resolved, Scope, Value};

use crate::api::AppState;
use crate::dto::{SettingsDto, SettingsPutDto, SettingsWriteDto};
use crate::error::ApiReject;

/// What one resolution needs: the person's home and this service's repository.
#[derive(Debug, Clone, Copy)]
struct Place<'a> {
    /// The home directory the person's files live in.
    home: &'a std::path::Path,
    /// This service's repository.
    repo: &'a std::path::Path,
}

impl<'a> Place<'a> {
    /// The place a request reads and writes.
    fn of(state: &'a AppState) -> Result<Place<'a>, ApiReject> {
        let home = state.home.as_deref().ok_or_else(|| {
            ApiReject::internal(
                "this service has no home directory, so it cannot read the settings: \
                 set SHPRD_HOME or HOME",
            )
        })?;
        Ok(Place {
            home,
            repo: &state.repo,
        })
    }

    /// The settings files, read.
    fn load(&self) -> Result<Loaded, ApiReject> {
        Loaded::read(self.home, Some(self.repo)).map_err(read_failure)
    }
}

/// `GET /api/settings`: every key, its value and the layer it came from.
pub(crate) fn read(state: &AppState) -> Result<SettingsDto, ApiReject> {
    let place = Place::of(state)?;
    let loaded = place.load()?;
    Ok(document(state, &loaded, loaded.resolve(None)))
}

/// How many settings writes this process has made: part of the board cache's
/// key, so a write is seen even when it leaves the file's length and time alone.
pub(crate) static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The stamps of every file the settings are read from (the person's file, their
/// pre-M9 config and the repository's committed file), plus [`WRITES`]. Equal
/// keys mean the settings read the same, so a reader can skip the read.
pub(crate) fn files_key(state: &AppState) -> (u64, Vec<Option<crate::ledger::Stamp>>) {
    use shprd_core::settings::{repo_file, user_config, user_file};
    let mut files = vec![repo_file(&state.repo)];
    if let Some(home) = state.home.as_deref() {
        files.push(user_file(home));
        files.push(user_config(home));
    }
    let stamps = files
        .iter()
        .map(|path| {
            std::fs::metadata(path)
                .ok()
                .map(|meta| (meta.len(), meta.modified().ok()))
        })
        .collect();
    (WRITES.load(std::sync::atomic::Ordering::Relaxed), stamps)
}

/// What every role is called, by role id: the person's names, else the built-in
/// ones. A service that cannot read the settings answers the built-in names, so
/// a screen never has to guess a word.
pub(crate) fn role_titles(state: &AppState) -> std::collections::BTreeMap<String, String> {
    use shprd_core::settings::{File, Request, resolve};
    let resolved = match Place::of(state).and_then(|place| place.load()) {
        Ok(loaded) => loaded.resolve(None),
        Err(_) => resolve(&File::default(), &Request::default()),
    };
    resolved.role_titles().into_iter().collect()
}

/// The provider and options `web up` uses when the request names none: the
/// `web.*` settings, or their built-in values when this service cannot read
/// them (no home directory, an unreadable file).
///
/// Unreadable settings are not an error here: the answer is the safe default —
/// Tailscale, the one provider that is not on the public internet — so a
/// broken settings file can only ever start a *more* private tunnel.
pub(crate) fn tunnel_defaults(
    state: &AppState,
) -> (
    shprd_remote::tunnel::Provider,
    shprd_remote::tunnel::Options,
) {
    use shprd_core::settings::{File, Request, resolve};
    let resolved = match Place::of(state).and_then(|place| place.load()) {
        Ok(loaded) => loaded.resolve(None),
        Err(_) => resolve(&File::default(), &Request::default()),
    };
    let provider = shprd_remote::tunnel::Provider::parse(resolved.web_tunnel())
        .unwrap_or(shprd_remote::tunnel::Provider::Tailscale);
    let options = shprd_remote::tunnel::Options {
        stable: resolved.web_stable(),
        cloudflared_name: resolved.web_cloudflared_name().to_owned(),
        cloudflared_host: resolved.web_cloudflared_host().to_owned(),
    };
    (provider, options)
}

/// The merge policy this service resolves, when it can read the settings at all.
///
/// It is the one setting an *action* reads: `task.accept` records a human's
/// approval, and only `tasks.merge = "ask"` waits for one. A service with no home
/// directory cannot resolve anything, so this answers `None` and the caller
/// leaves the decision to the run's rules rather than refusing for a reason it
/// could not check.
pub(crate) fn merge_policy(state: &AppState) -> Option<MergePolicy> {
    let document = read(state).ok()?;
    let row = document
        .values
        .iter()
        .find(|row| row.key == "tasks.merge")?;
    let text = row.value.as_ref()?.as_str()?;
    shprd_core::settings::merge_of(text)
}

/// `PUT /api/settings`: write one key, and answer the settings as they now are.
/// Whether a settings write is one only the person may make over the token door:
/// the merge mode (`tasks.merge`) and a role's permission mode
/// (`roles.<id>.perm`), which decide what runs or lands with no one watching. A body that is not a write is not one (the write
/// refuses it itself).
pub(crate) fn needs_person(body: &Bytes) -> bool {
    let Ok(request) = serde_json::from_slice::<SettingsPutDto>(body) else {
        return false;
    };
    // Read from the parsed key, so an alias (`land.merge`), padding or a
    // role id's case cannot go round the check on the raw text.
    std::iter::once(&request.key)
        .chain(request.also.iter().map(|more| &more.key))
        .any(|key| Key::parse(key).is_ok_and(|key| key.needs_person()))
}

/// Whether a write names `updates.auto`, by the parsed key (so padding or case
/// cannot go round it).
pub(crate) fn touches_updates_auto(body: &Bytes) -> bool {
    let Ok(request) = serde_json::from_slice::<SettingsPutDto>(body) else {
        return false;
    };
    std::iter::once(&request.key)
        .chain(request.also.iter().map(|more| &more.key))
        .any(|key| matches!(Key::parse(key), Ok(Key::UpdatesAuto)))
}

/// `POST /api/release-flow`: confirm or dismiss the flow read from the docs.
///
/// A confirm is one write of the three release keys for this repository, through
/// the same path a settings write takes, so it is judged and stored the same way.
pub(crate) fn answer_release_flow(
    state: &AppState,
    body: &Bytes,
) -> Result<SettingsWriteDto, ApiReject> {
    let request: shprd_api::dto::ReleaseFlowAnswerDto =
        serde_json::from_slice(body).map_err(|err| {
            ApiReject::bad_request(format!(
                "the body is not an answer: {err}; send {{\"answer\": \"confirm\"}} or \
                 {{\"answer\": \"dismiss\"}}"
            ))
        })?;
    let confirm = match request.answer.as_str() {
        "confirm" => true,
        "dismiss" => false,
        other => {
            return Err(ApiReject::bad_request(format!(
                "`{other}` is not an answer: send confirm or dismiss"
            )));
        }
    };
    if !confirm {
        crate::flow::settle(&state.repo);
        return read(state).map(|settings| SettingsWriteDto {
            outcome: shprd_api::dto::SettingsOutcomeDto::WasUnset,
            settings,
        });
    }
    let release = crate::release::settings(state.home.as_deref(), &state.repo);
    let Some(left) = crate::flow::pending(&state.repo, &release) else {
        return read(state).map(|settings| SettingsWriteDto {
            outcome: shprd_api::dto::SettingsOutcomeDto::WasUnset,
            settings,
        });
    };
    let mut keys: Vec<(&str, serde_json::Value)> = Vec::new();
    if let Some(target) = left.target {
        keys.push(("tasks.release_target", serde_json::json!(target)));
    }
    if let Some(sync) = left.sync {
        keys.push(("tasks.release_sync", serde_json::json!(sync)));
    }
    if !left.checks.is_empty() {
        keys.push(("tasks.release_checks", serde_json::json!(left.checks)));
    }
    let mut keys = keys.into_iter();
    let Some((first, value)) = keys.next() else {
        crate::flow::settle(&state.repo);
        return read(state).map(|settings| SettingsWriteDto {
            outcome: shprd_api::dto::SettingsOutcomeDto::WasUnset,
            settings,
        });
    };
    let also: Vec<serde_json::Value> = keys
        .map(|(key, value)| serde_json::json!({"key": key, "value": value}))
        .collect();
    let put = serde_json::json!({
        "key": first, "value": value, "for_repo": true, "also": also
    });
    let written = write(state, &Bytes::from(put.to_string()))?;
    crate::flow::settle(&state.repo);
    Ok(written)
}

pub(crate) fn write(state: &AppState, body: &Bytes) -> Result<SettingsWriteDto, ApiReject> {
    let place = Place::of(state)?;
    let request: SettingsPutDto = serde_json::from_slice(body).map_err(|err| {
        ApiReject::bad_request(format!(
            "the body is not a settings write: {err}; send {{\"key\": \"tasks.merge\", \"value\": \"checks\"}}"
        ))
    })?;
    // The key itself first, then the ones written with it, each checked alone.
    let mut changes: Vec<(Key, Option<Value>)> = Vec::new();
    let sent = std::iter::once((&request.key, &request.value))
        .chain(request.also.iter().map(|more| (&more.key, &more.value)));
    for (name, json) in sent {
        let key =
            Key::parse(name).map_err(|err| ApiReject::bad_request(format!("`{name}`: {err}")))?;
        let value = match json {
            Some(json) => Some(Value::from_json(json).ok_or_else(|| {
                ApiReject::bad_request(format!(
                    "`{}`: a value is a string, a number, a boolean or a list of strings",
                    key.name()
                ))
            })?),
            None => None,
        };
        if let Some(value) = &value {
            key.check(value)
                .map_err(|reason| ApiReject::bad_request(format!("`{}` {reason}", key.name())))?;
        }
        // A role's name is stored trimmed and cut; an empty one is no name at all.
        let value = key.normalized(value);
        changes.push((key, value));
    }
    let key = changes[0].0.clone();
    let loaded = place.load()?;
    let scope = match request.for_repo {
        true => Scope::Repo(loaded.repo.clone().ok_or_else(|| {
            ApiReject::internal("this service's repository has no name, so it has no entry")
        })?),
        false => Scope::You,
    };
    let checker = checker(state);
    // A role is only stored once the harness table has been asked: storing an
    // unchecked one would let a same-vendor reviewer in with no warning at all.
    if changes.iter().any(|(key, _)| key.decides_a_review())
        && let Some(reason) = checker.reason()
    {
        return Err(ApiReject::refused(format!(
            "`{}` cannot be stored: {reason}. Nothing was written",
            key.name()
        )));
    }
    // Check the settings the write would leave behind before it leaves
    // anything: a refused write never reaches the disk. A refusal that is
    // already in the file is not this write's to answer, so only the new ones
    // count.
    // An Everywhere write is judged on the person's own layer alone: a repository
    // that sets its own values for the role is not part of that verdict.
    let (before, after) = match scope {
        Scope::You => (
            check(&loaded.resolve_own(), &checker),
            check(&loaded.preview_own(&changes), &checker),
        ),
        Scope::Repo(_) => (
            check(&loaded.resolve(None), &checker),
            check(&loaded.preview_all(&scope, &changes, None), &checker),
        ),
    };
    let introduced = after.introduced(&before);
    if !introduced.is_empty() {
        return Err(ApiReject::refused(format!(
            "`{}` would be refused: {}",
            key.name(),
            introduced.join("; ")
        )));
    }
    // One write per key, each against the files as the one before left them.
    let mut written = None;
    let mut current = loaded;
    for (more, value) in &changes {
        if written.is_some() {
            current = place.load()?;
        }
        written = Some(
            current
                .write(place.home, &scope, more, value.clone(), None)
                .map_err(read_failure)?,
        );
    }
    let Some(written) = written else {
        return Err(ApiReject::internal("a settings write had no key"));
    };
    let loaded = current;
    // The board is cached on the settings files' stamps; this also moves it
    // when a write lands inside the file system's time resolution.
    WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // A settings write is a change a window has to see: the change file is what
    // a mod follows, and a role's name shows on the coordinator's tab at once.
    let _ = crate::changes::touch(
        &state.state_dir,
        crate::ledger::last_seq(&state.repo).unwrap_or(0),
    );
    let titled = match &key {
        Key::Role {
            id,
            field: shprd_core::settings::RoleField::Title,
        } => Some(id.as_str()),
        _ => None,
    };
    if let Some(id) = titled
        && let Some(role) = written.resolved.roles().into_iter().find(|role| {
            role.kind.value == shprd_core::settings::RoleKind::Coordinator && role.id == id
        })
    {
        // The tab follows the name; a host that cannot rename it is not a refused
        // write: the name is read again when the coordinator next starts.
        if let Err(reason) = state.agents.name_coordinator(&role.display_title()) {
            tracing::warn!(%reason, "the coordinator's tab was not renamed");
        }
    }
    // The answer's `yours` is read from the files as the write left them: an
    // Everywhere write changes the very layer it reports.
    let reread = place.load().ok();
    Ok(SettingsWriteDto {
        outcome: written.outcome.into(),
        settings: document(state, reread.as_ref().unwrap_or(&loaded), written.resolved),
    })
}

/// The DTO one resolution becomes.
fn document(state: &AppState, loaded: &Loaded, resolved: Resolved) -> SettingsDto {
    let checked = check(&resolved, &checker(state));
    let not_checked = checked
        .skipped()
        .filter(|_| resolved.names_a_pick())
        .map(str::to_owned);
    SettingsDto::from_resolved(
        &resolved,
        loaded.repo.as_deref(),
        checked.messages().to_vec(),
        not_checked,
    )
    .with_yours(&loaded.file.you)
}

/// The harness table this service was given, or why it has none.
fn checker(state: &AppState) -> Checker {
    Checker::load(state.data.as_ref())
}

/// The refusals the harness table has for these settings.
fn check(resolved: &Resolved, checker: &Checker) -> Checked {
    checker.check(resolved, Review::default())
}

/// The refusal a broken settings file produces.
///
/// It is the machine's file, but the message is the page's to show: a settings
/// page that silently drew defaults over a broken file would invite the person
/// to write over the file they wanted to fix.
fn read_failure(error: shprd_core::settings::SettingsError) -> ApiReject {
    ApiReject::refused(error.to_string())
}
