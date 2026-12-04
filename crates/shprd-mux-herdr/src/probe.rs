//! What a herdr server is, learned at connect: its version, its protocol and
//! which methods it answers.
//!
//! The probe pings the TUI socket (`{"method":"ping"}` → `pong` with `version`
//! and `protocol`) and reads the method list from `herdr api schema --json`.
//! The parsing is pure and fixture-tested; only [`HerdrMux::probe`] does I/O.
//! A method the server does not answer becomes a typed [`ProbeError`], never a
//! panic.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use shprd_mux::MuxError;

use crate::HerdrMux;

/// How long the socket may take to answer a ping.
const PING_TIMEOUT: Duration = Duration::from_secs(3);

/// How long a probe's answer is trusted before it is asked again.
///
/// herdr is upgraded under a running service; a capability learned once at
/// start must not outlive the server it was learned from (A28).
const PROBE_TTL: Duration = Duration::from_secs(10 * 60);

/// What the probe learned about one herdr server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// The server's version string, e.g. `"0.9.5"`.
    pub version: String,
    /// The socket protocol number the server speaks.
    pub protocol: u32,
    /// Whether the server answers `events.subscribe`.
    pub events_subscribe: bool,
    /// Whether the server answers `events.wait`.
    pub events_wait: bool,
}

/// Why a probe could not tell what the server is.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProbeError {
    /// No socket path is known, or nothing answered on it.
    #[error("herdr socket unreachable: {0}")]
    Unreachable(String),
    /// The server answered in a shape the probe does not know.
    #[error("herdr answered unexpectedly: {0}")]
    Malformed(String),
    /// The server does not answer this method.
    #[error("herdr does not answer {0}")]
    UnsupportedMethod(String),
    /// The server answered with another error.
    #[error("herdr refused {method}: {code}: {message}")]
    Host {
        /// The method that was asked.
        method: String,
        /// The host's error code.
        code: String,
        /// The host's message.
        message: String,
    },
}

impl From<ProbeError> for MuxError {
    fn from(error: ProbeError) -> Self {
        match error {
            ProbeError::UnsupportedMethod(_) => {
                MuxError::Unsupported("a method this herdr does not answer")
            }
            other => MuxError::command("probe herdr", other.to_string()),
        }
    }
}

/// The version and protocol out of one `ping` reply line.
pub(crate) fn parse_pong(method: &str, line: &str) -> Result<(String, u32), ProbeError> {
    let value: Value = serde_json::from_str(line.trim())
        .map_err(|error| ProbeError::Malformed(format!("not JSON: {error}")))?;
    if let Some(error) = value.get("error") {
        let code = error.get("code").and_then(Value::as_str).unwrap_or("");
        let message = error.get("message").and_then(Value::as_str).unwrap_or("");
        return Err(if is_unsupported_code(code) {
            ProbeError::UnsupportedMethod(method.to_string())
        } else {
            ProbeError::Host {
                method: method.to_string(),
                code: code.to_string(),
                message: message.to_string(),
            }
        });
    }
    let result = value
        .get("result")
        .ok_or_else(|| ProbeError::Malformed("no result".into()))?;
    let version = result
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| ProbeError::Malformed("pong without version".into()))?;
    let protocol = result
        .get("protocol")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| ProbeError::Malformed("pong without protocol".into()))?;
    Ok((version.to_string(), protocol))
}

/// Whether an error code means "no such method" rather than a failure.
fn is_unsupported_code(code: &str) -> bool {
    matches!(
        code,
        "unknown_method" | "method_not_found" | "unsupported" | "not_implemented"
    )
}

/// The method names in the output of `herdr api schema --json`.
pub(crate) fn parse_methods(schema: &str) -> Result<Vec<String>, ProbeError> {
    let value: Value = serde_json::from_str(schema)
        .map_err(|error| ProbeError::Malformed(format!("schema is not JSON: {error}")))?;
    let one_of = value
        .pointer("/schemas/request/oneOf")
        .and_then(Value::as_array)
        .ok_or_else(|| ProbeError::Malformed("schema lists no request methods".into()))?;
    Ok(one_of
        .iter()
        .filter_map(|entry| entry.pointer("/properties/method/const")?.as_str())
        .map(str::to_string)
        .collect())
}

/// Combine a pong and a method list into a [`Probe`].
pub(crate) fn build(version: String, protocol: u32, methods: &[String]) -> Probe {
    let has = |name: &str| methods.iter().any(|m| m == name);
    Probe {
        version,
        protocol,
        events_subscribe: has("events.subscribe"),
        events_wait: has("events.wait"),
    }
}

/// The socket path the way the herdr CLI finds it, and where it came from.
///
/// In order: the adapter's own socket, `HERDR_SOCKET_PATH`,
/// `$XDG_CONFIG_HOME/herdr/herdr.sock`, then `<home>/.config/herdr/herdr.sock`
/// (`home` is the adapter's `HOME` override, else `$HOME`). The environment is
/// passed in so the lookup is testable without `set_var`.
pub(crate) fn resolve_socket(
    explicit: Option<&Path>,
    home: Option<&Path>,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<(PathBuf, &'static str)> {
    let non_empty = |name: &str| env(name).filter(|v| !v.is_empty());
    if let Some(path) = explicit {
        return Some((path.to_path_buf(), "adapter"));
    }
    if let Some(path) = non_empty("HERDR_SOCKET_PATH") {
        return Some((PathBuf::from(path), "HERDR_SOCKET_PATH"));
    }
    if let Some(dir) = non_empty("XDG_CONFIG_HOME") {
        return Some((
            PathBuf::from(dir).join("herdr").join("herdr.sock"),
            "XDG_CONFIG_HOME default",
        ));
    }
    let home = home
        .map(Path::to_path_buf)
        .or_else(|| non_empty("HOME").map(PathBuf::from))?;
    Some((
        home.join(".config").join("herdr").join("herdr.sock"),
        "home default",
    ))
}

impl HerdrMux {
    /// The socket this adapter talks to: the one it was given, else
    /// `HERDR_SOCKET_PATH`, else herdr's own default (see [`resolve_socket`]).
    /// Which one is used is logged once.
    pub(crate) fn socket_path(&self) -> Result<PathBuf, ProbeError> {
        let env = |name: &str| std::env::var_os(name);
        let (path, source) = resolve_socket(self.socket.as_deref(), self.home.as_deref(), &env)
            .ok_or_else(|| ProbeError::Unreachable("no socket path is known".into()))?;
        if !self
            .socket_logged
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            tracing::info!(socket = %path.display(), source, "herdr socket path");
        }
        Ok(path)
    }

    /// Ping the TUI socket and read the method list, and remember the result.
    ///
    /// # Errors
    ///
    /// [`ProbeError`] when the socket is unknown or silent, or the answers are
    /// not in a shape this crate knows.
    pub fn probe(&self) -> Result<Probe, ProbeError> {
        let path = self.socket_path()?;
        let unreachable = |e: std::io::Error| ProbeError::Unreachable(e.to_string());
        let mut stream = UnixStream::connect(&path).map_err(unreachable)?;
        stream
            .set_read_timeout(Some(PING_TIMEOUT))
            .map_err(unreachable)?;
        stream
            .set_write_timeout(Some(PING_TIMEOUT))
            .map_err(unreachable)?;
        stream
            .write_all(b"{\"id\":\"shprd:probe\",\"method\":\"ping\",\"params\":{}}\n")
            .map_err(unreachable)?;
        let mut line = String::new();
        BufReader::new(stream)
            .read_line(&mut line)
            .map_err(unreachable)?;
        let (version, protocol) = parse_pong("ping", &line)?;
        let schema = self
            .call_text("read herdr api schema", &["api", "schema", "--json"])
            .map_err(|error| ProbeError::Unreachable(error.to_string()))?;
        let probe = build(version, protocol, &parse_methods(&schema)?);
        let at = std::time::Instant::now();
        match self.probed.lock() {
            Ok(mut slot) => *slot = Some((probe.clone(), at)),
            Err(poisoned) => *poisoned.into_inner() = Some((probe.clone(), at)),
        }
        Ok(probe)
    }

    /// The last successful probe, if any, asked again once it is older than
    /// [`PROBE_TTL`]: a herdr upgraded under a running service gets its new
    /// capabilities read. A server that does not answer the new probe keeps
    /// the last answer it gave.
    pub fn detected(&self) -> Option<Probe> {
        let kept = match self.probed.lock() {
            Ok(slot) => slot.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        let (probe, at) = kept?;
        if at.elapsed() < PROBE_TTL {
            return Some(probe);
        }
        match self.probe() {
            Ok(fresh) => Some(fresh),
            Err(_) => {
                // Kept for another window, so a silent server is not asked on
                // every call.
                let at = std::time::Instant::now();
                match self.probed.lock() {
                    Ok(mut slot) => *slot = Some((probe.clone(), at)),
                    Err(poisoned) => *poisoned.into_inner() = Some((probe.clone(), at)),
                }
                Some(probe)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    const PONG: &str = include_str!("../tests/fixtures/ping_pong.json");
    const UNSUPPORTED: &str = include_str!("../tests/fixtures/ping_unsupported.json");
    const SCHEMA: &str = include_str!("../tests/fixtures/api_schema.json");
    const SCHEMA_NO_EVENTS: &str = include_str!("../tests/fixtures/api_schema_no_events.json");

    #[test]
    fn a_pong_gives_version_and_protocol() {
        assert_eq!(parse_pong("ping", PONG).unwrap(), ("0.9.5".to_string(), 22));
    }

    #[test]
    fn an_unknown_method_is_a_typed_error() {
        let error = parse_pong("ping", UNSUPPORTED).unwrap_err();
        assert_eq!(error, ProbeError::UnsupportedMethod("ping".into()));
        assert!(matches!(MuxError::from(error), MuxError::Unsupported(_)));
    }

    #[test]
    fn garbage_is_malformed_not_a_panic() {
        assert!(matches!(
            parse_pong("ping", "nope"),
            Err(ProbeError::Malformed(_))
        ));
        assert!(matches!(
            parse_pong("ping", r#"{"result":{}}"#),
            Err(ProbeError::Malformed(_))
        ));
    }

    #[test]
    fn events_subscribe_is_detected_from_the_schema() {
        let probe = build("0.9.5".into(), 22, &parse_methods(SCHEMA).unwrap());
        assert!(probe.events_subscribe && probe.events_wait);
        let old = build("0.1".into(), 3, &parse_methods(SCHEMA_NO_EVENTS).unwrap());
        assert!(!old.events_subscribe && !old.events_wait);
    }

    #[test]
    fn a_schema_without_methods_is_malformed() {
        assert!(matches!(parse_methods("{}"), Err(ProbeError::Malformed(_))));
    }

    /// MA12: with no variable set, herdr's default socket path is found.
    #[test]
    fn the_default_socket_is_found_without_the_variable() {
        let none = |_: &str| None;
        let xdg = |n: &str| (n == "XDG_CONFIG_HOME").then(|| "/x/cfg".into());
        let home = |n: &str| (n == "HOME").then(|| "/h".into());
        let var = |n: &str| (n == "HERDR_SOCKET_PATH").then(|| "/v.sock".into());
        assert_eq!(resolve_socket(None, None, &none), None);
        assert_eq!(
            resolve_socket(None, None, &xdg).unwrap().0,
            PathBuf::from("/x/cfg/herdr/herdr.sock")
        );
        assert_eq!(
            resolve_socket(None, None, &home).unwrap().0,
            PathBuf::from("/h/.config/herdr/herdr.sock")
        );
        assert_eq!(
            resolve_socket(None, None, &var).unwrap().0,
            PathBuf::from("/v.sock")
        );
        // The adapter's own socket wins over everything.
        let own = Path::new("/own.sock");
        assert_eq!(resolve_socket(Some(own), None, &var).unwrap().0, own);
        // The adapter's HOME override beats the process's HOME.
        assert_eq!(
            resolve_socket(None, Some(Path::new("/p")), &home)
                .unwrap()
                .0,
            PathBuf::from("/p/.config/herdr/herdr.sock")
        );
    }

    #[test]
    fn a_missing_socket_is_unreachable() {
        let mux = HerdrMux::new().with_environment("/nonexistent/h.sock", "/nonexistent");
        assert!(matches!(mux.probe(), Err(ProbeError::Unreachable(_))));
        assert!(mux.detected().is_none());
    }
}

#[cfg(test)]
mod connect_tests {
    #![allow(clippy::unwrap_used)]

    use crate::HerdrMux;

    #[test]
    fn connect_probe_on_a_dead_socket_leaves_nothing_detected() {
        let dir = std::env::temp_dir().join("shprd-probe-dead-socket");
        let mux = HerdrMux::new()
            .with_environment(dir.join("none.sock"), &dir)
            .probed_at_connect();
        assert!(mux.detected().is_none());
        assert!(mux.probe().is_err());
    }
}
