//! Reader for the Codex CLI conversation record.
//!
//! Codex writes one JSONL rollout per session under
//! `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`. Each line is an envelope
//! with a `type` and a `payload`; `event_msg` payloads carry the rate-limit
//! snapshot (`token_count`) and the provider errors.
//!
//! The cut reader is ported from Shepherdr's `provider_cut`
//! (`mods/tasks/bin/herdr_task/provider.py`, commit `a3f327a`, MIT); see
//! `THIRD_PARTY_NOTICES.md`.

use std::path::Path;

use super::{
    Cut, NUDGE_MARK, ReadError, RecordError, SHPRD_MARK, Scan, Usage, classify, classify_coded,
    cut_incremental, each_json_line, parse_rfc3339_ms, secs_to_ms, status_of, truncate,
    value_words,
};

/// Scan one Codex rollout for errors and usage.
///
/// Only entries at or after `since_ms` are considered; the newest such
/// reading wins. Malformed lines are skipped rather than failing the scan.
pub fn scan_codex(path: &Path, since_ms: u64) -> Result<Scan, ReadError> {
    let mut scan = Scan::default();
    each_json_line(path, |line| {
        let Some(at) = line
            .get("timestamp")
            .and_then(|v| v.as_str())
            .and_then(parse_rfc3339_ms)
        else {
            return;
        };
        if at < since_ms {
            return;
        }
        scan.last_activity_ms = Some(scan.last_activity_ms.unwrap_or(at).max(at));
        let Some(payload) = line.get("payload") else {
            return;
        };
        let kind = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if kind == "token_count" {
            if let Some(usage) = usage_of(payload) {
                scan.usage = Some(usage);
            }
            return;
        }
        if !kind.to_lowercase().contains("error") {
            return;
        }
        let message = payload
            .get("message")
            .or_else(|| payload.get("error").and_then(|e| e.get("message")))
            .and_then(|v| v.as_str())
            .unwrap_or(kind);
        scan.last_error = Some(RecordError {
            kind: classify(&format!("{kind} {message}")),
            message: truncate(message),
            at_ms: Some(at),
            resets_at_ms: None,
        });
    })?;
    Ok(scan)
}

/// The provider cut a Codex rollout ends on, or `None` when it carried on.
///
/// Codex records a turn's end as `task_complete` or `turn_aborted` with an
/// `error` object; a new turn (`task_started`), a normal assistant item, or a
/// person's message after it means the cut is over. A message shprd itself sent
/// to carry on does not start the tries again (`NUDGE_MARK`).
pub fn cut_codex(path: &Path) -> Result<Option<Cut>, ReadError> {
    cut_incremental(path, |line, cut, tries| {
        let Some(payload) = line.get("payload") else {
            return;
        };
        let kind = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match (line.get("type").and_then(|v| v.as_str()), kind) {
            (Some("event_msg"), "task_started") => *cut = None,
            // Codex's own `error` event is how a provider failure is recorded
            // (`codex_error_info` is `usage_limit_exceeded` or an object for the
            // connection kinds); `stream_error` is the same for a dropped
            // stream. The turn then ends with a `task_complete` that carries no
            // error of its own, so that line must not clear the cut (NA9).
            (Some("event_msg"), "error" | "stream_error") => {
                let message = payload
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("codex reported an error");
                let code = error_code(payload.get("codex_error_info"));
                let at = line
                    .get("timestamp")
                    .and_then(|v| v.as_str())
                    .and_then(parse_rfc3339_ms)
                    .unwrap_or_default();
                let stream = kind == "stream_error";
                // A stream error is a retry notice: it counts as one try per
                // standing cut, not one per reconnect attempt.
                if !(stream && cut.is_some()) {
                    *tries = tries.saturating_add(1);
                }
                let prefix = if stream { STREAM_CUT } else { EVENT_CUT };
                *cut = Some(Cut {
                    id: format!("{prefix}{at}"),
                    kind: classify_coded(&code, status_of(Some(payload)), message),
                    message: truncate(message),
                    at_ms: at,
                    resets_at_ms: shprd_agents::exhausted::reset_at_ms(message),
                    tries: *tries,
                });
            }
            (Some("event_msg"), "task_complete" | "turn_aborted") => {
                let Some(error) = payload.get("error").filter(|e| e.is_object()) else {
                    // The end of a turn that already recorded its own error
                    // event keeps that cut; any other end is a clean one.
                    if !cut.as_ref().is_some_and(|c| c.id.starts_with(EVENT_CUT)) {
                        *cut = None;
                    }
                    return;
                };
                *tries = tries.saturating_add(1);
                let message = error
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("codex reported an error");
                let code = error
                    .get("codex_error_info")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let at = line
                    .get("timestamp")
                    .and_then(|v| v.as_str())
                    .and_then(parse_rfc3339_ms)
                    .unwrap_or_default();
                let id = payload
                    .get("turn_id")
                    .and_then(|v| v.as_str())
                    .map(|turn| format!("codex-{turn}"))
                    .unwrap_or_else(|| format!("codex-{at}"));
                *cut = Some(Cut {
                    id,
                    kind: classify_coded(code, status_of(Some(error)), message),
                    message: truncate(message),
                    at_ms: at,
                    resets_at_ms: shprd_agents::exhausted::reset_at_ms(message),
                    tries: *tries,
                });
            }
            (Some("response_item"), _) => {
                let role = payload.get("role").and_then(|v| v.as_str());
                // A retry notice that recovered is not a cut: any later item
                // means the turn carried on (MA17). A real error stays until an
                // assistant message or a person's line.
                if role == Some("assistant") || cut.as_ref().is_some_and(is_stream_cut) {
                    *cut = None;
                }
                // Real rollouts record a person's line as a `response_item`
                // with `role: user` (MA9).
                if role == Some("user") {
                    let words = payload.get("content").map(value_words).unwrap_or_default();
                    person_line(&words, cut, tries);
                }
            }
            (Some("event_msg"), "user_message") => {
                let words = payload
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                person_line(words, cut, tries);
            }
            _ => {}
        }
    })
}

/// The id prefix of a cut read from an `error` or `stream_error` event.
const EVENT_CUT: &str = "codex-event-";

/// The id prefix of a cut read from a `stream_error` event (it starts with
/// [`EVENT_CUT`], so the end of a turn keeps it).
const STREAM_CUT: &str = "codex-event-stream-";

/// Whether `cut` came from a `stream_error` retry notice.
fn is_stream_cut(cut: &Cut) -> bool {
    cut.id.starts_with(STREAM_CUT)
}

/// Fold a person's (or shprd's own) message into the cut and the tries.
fn person_line(words: &str, cut: &mut Option<Cut>, tries: &mut u32) {
    if words.contains(SHPRD_MARK) {
        return;
    }
    *cut = None;
    if !words.contains(NUDGE_MARK) {
        *tries = 0;
    }
}

/// The name of a `codex_error_info`: the string itself, or the single key of an
/// object (`{"http_connection_failed": {...}}`).
fn error_code(info: Option<&serde_json::Value>) -> String {
    match info {
        Some(serde_json::Value::String(name)) => name.clone(),
        Some(serde_json::Value::Object(map)) => map.keys().next().cloned().unwrap_or_default(),
        _ => String::new(),
    }
}

/// The usage of the busiest rate-limit window in a `token_count` payload.
///
/// Codex reports a `primary` window and sometimes a `secondary` one; the one
/// with the higher `used_percent` is the binding limit.
fn usage_of(payload: &serde_json::Value) -> Option<Usage> {
    let limits = payload.get("rate_limits")?;
    let windows = ["primary", "secondary"]
        .iter()
        .filter_map(|key| limits.get(*key))
        .filter_map(usage_of_window);
    windows.max_by(|a, b| {
        a.used_percent
            .partial_cmp(&b.used_percent)
            .unwrap_or(std::cmp::Ordering::Equal)
    })
}

/// Turn one rate-limit window object into [`Usage`].
fn usage_of_window(window: &serde_json::Value) -> Option<Usage> {
    let used_percent = window.get("used_percent")?.as_f64()?;
    Some(Usage {
        used_percent,
        resets_at_ms: window
            .get("resets_at")
            .and_then(|v| v.as_i64())
            .and_then(secs_to_ms),
        window_minutes: window.get("window_minutes").and_then(|v| v.as_u64()),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::records::{ErrorKind, NUDGE_MARK, Verdict};

    /// Write `lines` to `name` inside a fresh temp dir and return its path.
    fn fixture(name: &str, lines: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, lines.join("\n")).unwrap();
        (dir, path)
    }

    const OLD_USAGE: &str = r#"{"timestamp":"2026-09-01T00:00:00Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"primary","primary":{"used_percent":10.0,"window_minutes":300,"resets_at":1788220800},"secondary":null}}}"#;
    const USAGE: &str = r#"{"timestamp":"2026-10-27T04:00:00Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"primary","primary":{"used_percent":40.5,"window_minutes":300,"resets_at":1793077200},"secondary":{"used_percent":88.0,"window_minutes":10080,"resets_at":1793682000},"credits":null,"plan_type":"pro"}}}"#;
    const LATER_USAGE: &str = r#"{"timestamp":"2026-10-27T05:00:00Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":96.0,"window_minutes":300,"resets_at":1793077200}}}}"#;
    const LIMIT_ERROR: &str = r#"{"timestamp":"2026-10-27T05:30:00Z","type":"event_msg","payload":{"type":"error","message":"stream error: rate limit reached"}}"#;

    #[test]
    fn keeps_the_latest_usage_and_the_newest_error() {
        let (_dir, path) = fixture(
            "rollout.jsonl",
            &[OLD_USAGE, r#"{"oops"#, USAGE, LATER_USAGE, LIMIT_ERROR],
        );
        let scan = scan_codex(&path, 1_792_972_800_000).unwrap();
        let usage = scan.usage.unwrap();
        assert!((usage.used_percent - 96.0).abs() < f64::EPSILON);
        assert_eq!(usage.resets_at_ms, Some(1_793_077_200_000));
        assert_eq!(usage.window_minutes, Some(300));
        let error = scan.last_error.unwrap();
        assert_eq!(error.kind, ErrorKind::RateLimit);
        assert_eq!(error.at_ms, Some(1_793_079_000_000));
        assert_eq!(scan.last_activity_ms, Some(1_793_079_000_000));
    }

    #[test]
    fn picks_the_binding_window_and_ignores_entries_before_the_cutoff() {
        let (_dir, path) = fixture("rollout.jsonl", &[OLD_USAGE, USAGE]);
        let scan = scan_codex(&path, 1_792_972_800_000).unwrap();
        assert!((scan.usage.unwrap().used_percent - 88.0).abs() < f64::EPSILON);
        assert!(scan.last_error.is_none());

        let scan = scan_codex(&path, 1_800_000_000_000).unwrap();
        assert!(scan.usage.is_none());
        assert!(scan.last_activity_ms.is_none());
    }

    #[test]
    fn the_latest_error_wins() {
        let auth = r#"{"timestamp":"2026-10-27T06:00:00Z","type":"event_msg","payload":{"type":"error","message":"401 invalid api key"}}"#;
        let (_dir, path) = fixture("rollout.jsonl", &[LIMIT_ERROR, auth]);
        let scan = scan_codex(&path, 1_792_972_800_000).unwrap();
        let error = scan.last_error.unwrap();
        assert_eq!(error.kind, ErrorKind::Auth);
        assert_eq!(error.at_ms, Some(1_793_080_800_000));
    }

    /// One Codex turn that ended on `message` with code `code`.
    fn cut_line(turn: &str, code: &str, message: &str) -> String {
        format!(
            r#"{{"timestamp":"2026-10-27T06:30:00Z","type":"event_msg","payload":{{"type":"task_complete","turn_id":"{turn}","error":{{"message":"{message}","codex_error_info":"{code}"}}}}}}"#
        )
    }

    const ANSWER: &str = r#"{"timestamp":"2026-10-27T06:40:00Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"carrying on"}]}}"#;
    const NEW_TURN: &str = r#"{"timestamp":"2026-10-27T06:41:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t9"}}"#;

    #[test]
    fn a_cut_is_classified_per_error_class() {
        let cases = [
            (
                "t1",
                "rate_limit",
                "rate limit reached",
                ErrorKind::RateLimit,
                Verdict::Passing,
                "Rate limited",
            ),
            (
                "t2",
                "usage_limit_exceeded",
                "usage limit reached",
                ErrorKind::Quota,
                Verdict::Lasting,
                "Out of allowance",
            ),
            (
                "t3",
                "unauthorized",
                "401 Unauthorized",
                ErrorKind::Auth,
                Verdict::Lasting,
                "Signed out",
            ),
            (
                "t4",
                "server_overloaded",
                "server overloaded",
                ErrorKind::Overloaded,
                Verdict::Passing,
                "Provider overloaded",
            ),
            (
                "t5",
                "invalid_request",
                "invalid request",
                ErrorKind::Other,
                Verdict::Lasting,
                "Provider error",
            ),
        ];
        for (turn, code, message, kind, verdict, reason) in cases {
            let line = cut_line(turn, code, message);
            let (_dir, path) = fixture("rollout.jsonl", &[&line]);
            let cut = cut_codex(&path).unwrap().expect("a cut");
            assert_eq!(cut.kind, kind, "{code}");
            assert_eq!(cut.verdict(), verdict, "{code}");
            assert_eq!(cut.reason(), reason, "{code}");
            assert_eq!(cut.id, format!("codex-{turn}"));
        }
    }

    #[test]
    fn a_later_answer_or_a_new_turn_ends_the_cut() {
        let error = cut_line("t1", "rate_limit", "rate limit reached");
        let (_dir, path) = fixture("rollout.jsonl", &[&error, ANSWER]);
        assert!(cut_codex(&path).unwrap().is_none());
        let (_dir, path) = fixture("rollout.jsonl", &[&error, NEW_TURN]);
        assert!(cut_codex(&path).unwrap().is_none());
    }

    #[test]
    fn tries_count_cut_turns_since_a_person_wrote() {
        let first = cut_line("t1", "server_overloaded", "server overloaded");
        let second = cut_line("t2", "server_overloaded", "server overloaded");
        let nudge = format!(
            r#"{{"timestamp":"2026-10-27T06:31:00Z","type":"event_msg","payload":{{"type":"user_message","message":"Carry on: {NUDGE_MARK} (provider overloaded)"}}}}"#
        );
        let (_dir, path) = fixture("rollout.jsonl", &[&first, &nudge, &second]);
        assert_eq!(cut_codex(&path).unwrap().unwrap().tries, 2);

        let person = r#"{"timestamp":"2026-10-27T06:32:00Z","type":"event_msg","payload":{"type":"user_message","message":"try again"}}"#;
        let third = cut_line("t3", "server_overloaded", "server overloaded");
        let (_dir, path) = fixture("rollout.jsonl", &[&first, &nudge, &second, person, &third]);
        assert_eq!(cut_codex(&path).unwrap().unwrap().tries, 1);
    }

    #[test]
    fn classifies_an_error_only_payload() {
        let auth = r#"{"timestamp":"2026-10-27T05:30:00Z","type":"event_msg","payload":{"type":"error","message":"401 Unauthorized"}}"#;
        let (_dir, path) = fixture("rollout.jsonl", &[auth]);
        let scan = scan_codex(&path, 0).unwrap();
        assert_eq!(scan.last_error.unwrap().kind, ErrorKind::Auth);
    }

    /// The shape Codex's protocol gives a provider failure: an `error` event
    /// with `codex_error_info`, then a `task_complete` that has no error of its
    /// own. No real limited rollout exists on this machine, so the lines follow
    /// the protocol's own field names (NA9).
    const USAGE_ERROR: &str = r#"{"timestamp":"2026-12-02T06:30:00Z","type":"event_msg","payload":{"type":"error","message":"You've hit your usage limit. Upgrade to Pro, or try again at Dec 18th, 2099 6:50 AM.","codex_error_info":"usage_limit_exceeded"}}"#;
    const BARE_COMPLETE: &str = r#"{"timestamp":"2026-12-02T06:30:01Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t7","last_agent_message":null}}"#;

    #[test]
    fn an_error_event_is_the_cut_and_the_bare_task_complete_after_it_keeps_it() {
        let (_dir, path) = fixture("rollout.jsonl", &[NEW_TURN, USAGE_ERROR, BARE_COMPLETE]);
        let cut = cut_codex(&path).unwrap().expect("the error event is a cut");
        assert_eq!(cut.kind, ErrorKind::Quota);
        assert_eq!(cut.verdict(), Verdict::Lasting);
        assert!(cut.resets_at_ms.is_some(), "the printed reset is read");
        assert_eq!(cut.tries, 1);
    }

    #[test]
    fn a_stream_error_with_an_object_code_is_a_passing_cut_and_a_new_turn_clears_it() {
        let stream = r#"{"timestamp":"2026-12-02T06:30:00Z","type":"event_msg","payload":{"type":"stream_error","message":"Reconnecting... 2/5","codex_error_info":{"response_stream_connection_failed":{"http_status_code":null}}}}"#;
        let (_dir, path) = fixture("rollout.jsonl", &[stream]);
        let cut = cut_codex(&path).unwrap().expect("a stream cut");
        assert_eq!(cut.kind, ErrorKind::Overloaded);
        let (_dir, path) = fixture("rollout.jsonl", &[stream, NEW_TURN]);
        assert!(cut_codex(&path).unwrap().is_none());
    }

    /// A person's line as a real rollout records it: a `response_item` with
    /// `role: user` and `input_text` parts.
    const REAL_USER: &str = r#"{"timestamp":"2026-12-02T06:35:00Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"try again"}]}}"#;
    const REAL_CALL: &str = r#"{"timestamp":"2026-12-02T06:30:05Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{}","call_id":"c1"}}"#;
    const STREAM: &str = r#"{"timestamp":"2026-12-02T06:30:00Z","type":"event_msg","payload":{"type":"stream_error","message":"Reconnecting... 2/5","codex_error_info":{"response_stream_connection_failed":{"http_status_code":null}}}}"#;
    const OVERLOAD_ERROR: &str = r#"{"timestamp":"2026-12-02T06:36:00Z","type":"event_msg","payload":{"type":"error","message":"server overloaded","codex_error_info":"server_overloaded"}}"#;

    #[test]
    fn a_real_shaped_person_line_restarts_the_tries() {
        let (_dir, path) = fixture(
            "rollout.jsonl",
            &[OVERLOAD_ERROR, NEW_TURN, REAL_USER, OVERLOAD_ERROR],
        );
        assert_eq!(cut_codex(&path).unwrap().unwrap().tries, 1);
    }

    #[test]
    fn a_stream_error_followed_by_a_tool_call_is_not_a_cut() {
        let (_dir, path) = fixture("rollout.jsonl", &[STREAM, REAL_CALL]);
        assert!(cut_codex(&path).unwrap().is_none());
        let (_dir, path) = fixture("rollout.jsonl", &[STREAM]);
        assert!(cut_codex(&path).unwrap().is_some());
    }
}
