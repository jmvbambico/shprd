//! The service client: finds the one running `shprd serve` the way the desktop
//! mods do, and reads its board.
//!
//! `service.json` names a port and an `id`; the bearer token is only sent once
//! `/api/health` answers with that same `id`, so a stale record never leaks it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use shprd_api::dto::{
    Action, ActionReply, AnswerAsk, AskReply, ChatAnswerDto, ChatAnswerReply, ChatDto, ChatSendDto,
    ChatSendReply, ChatStopDto, ChatStopReply, HealthDto, SettingsDto, SettingsPutDto,
    SettingsWriteDto, SnapshotDto, TaskChangesDto,
};

/// Why the service could not be reached.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// No usable `service.json` or token: nothing is serving.
    #[error("no shprd service is running (start `shprd serve`)")]
    NotRunning,
    /// The port answered, but not as the service the record names.
    #[error("the port in service.json is held by something else")]
    WrongService,
    /// The request failed or the answer was not what the service sends.
    #[error("the service did not answer: {0}")]
    Request(String),
}

/// The fields of `service.json` a client needs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServiceRecord {
    /// The loopback port the service listens on.
    pub port: u16,
    /// The service's identity, for the health handshake.
    pub id: String,
}

/// Parses the text of a `service.json`; a record with no port or id is none.
pub fn parse_record(text: &str) -> Option<ServiceRecord> {
    let record: ServiceRecord = serde_json::from_str(text).ok()?;
    (record.port != 0 && !record.id.is_empty()).then_some(record)
}

/// The state directory: `$XDG_STATE_HOME/shprd`, else `$HOME/.local/state/shprd`.
pub fn state_dir(home: &Path, xdg_state: Option<&str>) -> PathBuf {
    let base = match xdg_state {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => home.join(".local/state"),
    };
    base.join("shprd")
}

/// A connected, handshaken client.
#[derive(Debug, Clone)]
pub struct Client {
    base: String,
    port: u16,
    token: String,
    repo: Option<String>,
    agent: ureq::Agent,
    /// The service's version from the handshake, to tell an older client
    /// from an answer that is simply broken.
    version: String,
}

impl Client {
    /// Connects through the discovery files under `dir`.
    ///
    /// `repo` scopes repository reads (`?repo=`); `None` lets the service pick
    /// its only repository.
    pub fn connect(dir: &Path, repo: Option<String>) -> Result<Self, ClientError> {
        let text = std::fs::read_to_string(dir.join("service.json"))
            .map_err(|_| ClientError::NotRunning)?;
        let record = parse_record(&text).ok_or(ClientError::NotRunning)?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .into();
        let base = format!("http://127.0.0.1:{}", record.port);
        let health: HealthDto = get_json(&agent, &format!("{base}/api/health"), None, None)?;
        if health.id.as_deref() != Some(record.id.as_str()) {
            return Err(ClientError::WrongService);
        }
        let token = std::fs::read_to_string(dir.join("token"))
            .map_err(|_| ClientError::NotRunning)?
            .trim()
            .to_owned();
        if token.is_empty() {
            return Err(ClientError::NotRunning);
        }
        Ok(Self {
            base,
            port: record.port,
            token,
            repo,
            agent,
            version: health.version,
        })
    }

    /// The `GET /api/ws` URL for this service, with the token in the query.
    ///
    /// A browser — and this socket — cannot set a header on a handshake, so the
    /// service accepts the bearer token in the query on that one route; the
    /// socket never leaves loopback.
    pub fn socket_url(&self) -> String {
        format!(
            "ws://127.0.0.1:{}/api/ws?token={}",
            self.port,
            encode(&self.token)
        )
    }

    /// `GET /api/health`.
    pub fn health(&self) -> Result<HealthDto, ClientError> {
        get_json(
            &self.agent,
            &format!("{}/api/health", self.base),
            None,
            Some(&self.version),
        )
    }

    /// `GET /api/state`: the whole board.
    pub fn state(&self) -> Result<SnapshotDto, ClientError> {
        let mut url = format!("{}/api/state", self.base);
        if let Some(repo) = &self.repo {
            url.push_str("?repo=");
            url.push_str(&encode(repo));
        }
        get_json(&self.agent, &url, Some(&self.token), Some(&self.version))
    }

    /// `GET /api/tasks/{id}/changes`: what a task changed, protected paths included.
    pub fn changes(&self, task: &str) -> Result<TaskChangesDto, ClientError> {
        let mut url = format!("{}/api/tasks/{}/changes", self.base, encode(task));
        if let Some(repo) = &self.repo {
            url.push_str("?repo=");
            url.push_str(&encode(repo));
        }
        get_json(&self.agent, &url, Some(&self.token), Some(&self.version))
    }
}

impl Client {
    /// `GET /api/chat`: a space's conversation. With neither cursor, the newest
    /// page; `since` follows forward, `before` goes back.
    pub fn chat_page(
        &self,
        space: &str,
        since: &str,
        before: &str,
    ) -> Result<ChatDto, ClientError> {
        let mut url = format!("{}/api/chat?space={}", self.base, encode(space));
        if !since.is_empty() {
            url.push_str("&since=");
            url.push_str(&encode(since));
        }
        if !before.is_empty() {
            url.push_str("&before=");
            url.push_str(&encode(before));
        }
        get_json(&self.agent, &url, Some(&self.token), Some(&self.version))
    }

    /// `POST /api/chat`: one line of the person's input.
    pub fn chat_send(&self, space: &str, text: &str) -> Result<ChatSendReply, ClientError> {
        let body = ChatSendDto {
            space: space.to_owned(),
            text: text.to_owned(),
            attachments: None,
        };
        self.post("/api/chat", &body)
    }

    /// `POST /api/chat/stop`: Escape in the space's agent.
    pub fn chat_stop(&self, space: &str) -> Result<ChatStopReply, ClientError> {
        let body = ChatStopDto {
            space: space.to_owned(),
        };
        self.post("/api/chat/stop", &body)
    }

    /// `POST /api/chat/answer`: answer the question the terminal waits on.
    pub fn chat_answer(&self, body: &ChatAnswerDto) -> Result<ChatAnswerReply, ClientError> {
        self.post("/api/chat/answer", body)
    }

    /// `POST /api/asks/answer`: answer one ask.
    pub fn answer_ask(&self, body: &AnswerAsk) -> Result<AskReply, ClientError> {
        self.post("/api/asks/answer", body)
    }

    /// `GET /api/settings`: every key, its value and the layer it came from.
    pub fn settings(&self) -> Result<SettingsDto, ClientError> {
        get_json(
            &self.agent,
            &format!("{}/api/settings", self.base),
            Some(&self.token),
            Some(&self.version),
        )
    }

    /// `PUT /api/settings`: writes (or, with no value, removes) one key. A write
    /// the service refuses comes back as its own message, not a status code.
    pub fn settings_put(&self, body: &SettingsPutDto) -> Result<SettingsWriteDto, ClientError> {
        let text =
            serde_json::to_string(body).map_err(|err| ClientError::Request(err.to_string()))?;
        let request = self.agent.put(&format!("{}/api/settings", self.base));
        self.send_checked(request.config().http_status_as_error(false).build(), text)
    }

    /// `POST /api/action`: one of the existing action kinds, as the person.
    ///
    /// A refusal is an error carrying the service's own one-line reason, so the
    /// panel can show why a key did nothing.
    pub fn act(&self, action: &Action) -> Result<ActionReply, ClientError> {
        let body =
            serde_json::to_string(action).map_err(|err| ClientError::Request(err.to_string()))?;
        let request = self.agent.post(&format!("{}/api/action", self.base));
        self.send_checked(request.config().http_status_as_error(false).build(), body)
    }

    /// Sends a JSON body with the token; a refusal is the service's own message.
    fn send_checked<T: serde::de::DeserializeOwned>(
        &self,
        request: ureq::RequestBuilder<ureq::typestate::WithBody>,
        body: String,
    ) -> Result<T, ClientError> {
        let mut response = request
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("Content-Type", "application/json")
            .header("X-Shprd", "1")
            .send(body)
            .map_err(|err| ClientError::Request(err.to_string()))?;
        let ok = response.status().is_success();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|err| ClientError::Request(err.to_string()))?;
        if ok {
            serde_json::from_str(&text)
                .map_err(|err| ClientError::Request(older_client(&err, Some(&self.version))))
        } else {
            let reason = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("message").and_then(|m| m.as_str().map(str::to_owned)))
                .unwrap_or_else(|| format!("refused ({})", response.status()));
            Err(ClientError::Request(reason))
        }
    }

    fn post<B: serde::Serialize, T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, ClientError> {
        let text =
            serde_json::to_string(body).map_err(|err| ClientError::Request(err.to_string()))?;
        let request = self.agent.post(&format!("{}{}", self.base, path));
        self.send_checked(request.config().http_status_as_error(false).build(), text)
    }
}

fn get_json<T: serde::de::DeserializeOwned>(
    agent: &ureq::Agent,
    url: &str,
    token: Option<&str>,
    version: Option<&str>,
) -> Result<T, ClientError> {
    let mut request = agent.get(url);
    if let Some(token) = token {
        request = request.header("Authorization", &format!("Bearer {token}"));
    }
    let mut response = request
        .call()
        .map_err(|err| ClientError::Request(err.to_string()))?;
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|err| ClientError::Request(err.to_string()))?;
    serde_json::from_str(&text).map_err(|err| ClientError::Request(older_client(&err, version)))
}

/// The line shown when the service's answer parses to nothing this build knows:
/// a newer service that added a status or a card kind is not an outage.
///
/// Only a service of another version than this client is blamed on the
/// client's age; the same version answering something unreadable is a bug.
fn older_client(err: &serde_json::Error, service_version: Option<&str>) -> String {
    match service_version {
        Some(env!("CARGO_PKG_VERSION")) => {
            format!("the service answered something this client could not read ({err})")
        }
        _ => format!("this client is older than the service; update shprd ({err})"),
    }
}

#[cfg(test)]
mod version_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::older_client;

    #[test]
    fn only_another_version_is_blamed_on_the_client() {
        let err = serde_json::from_str::<u8>("x").unwrap_err();
        let same = older_client(&err, Some(env!("CARGO_PKG_VERSION")));
        assert!(!same.contains("older"), "{same}");
        assert!(older_client(&err, Some("0.0.0-other")).contains("older"));
        assert!(older_client(&err, None).contains("older"));
    }
}

/// Percent-encodes a query value.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn record_needs_port_and_id() {
        assert!(parse_record(r#"{"port":8080,"id":"a","pid":1}"#).is_some());
        assert!(parse_record(r#"{"port":0,"id":"a"}"#).is_none());
        assert!(parse_record(r#"{"port":80,"id":""}"#).is_none());
        assert!(parse_record("nope").is_none());
    }

    #[test]
    fn state_dir_obeys_xdg() {
        let home = Path::new("/h");
        assert_eq!(state_dir(home, Some("/x")), Path::new("/x/shprd"));
        assert_eq!(
            state_dir(home, Some("")),
            Path::new("/h/.local/state/shprd")
        );
        assert_eq!(state_dir(home, None), Path::new("/h/.local/state/shprd"));
    }

    #[test]
    fn missing_record_is_not_running() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            Client::connect(dir.path(), None),
            Err(ClientError::NotRunning)
        ));
    }

    #[test]
    fn encodes_query() {
        assert_eq!(encode("/a b"), "/a%20b");
    }

    #[test]
    fn the_socket_url_carries_the_port_and_the_token() {
        let client = Client {
            base: "http://127.0.0.1:18080".to_owned(),
            port: 18080,
            token: "abc".to_owned(),
            repo: None,
            agent: ureq::Agent::config_builder().build().into(),
            version: String::new(),
        };
        assert_eq!(client.socket_url(), "ws://127.0.0.1:18080/api/ws?token=abc");
    }
}
