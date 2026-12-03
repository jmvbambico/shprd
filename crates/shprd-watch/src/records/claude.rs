//! Reader for the Claude CLI conversation record.
//!
//! Claude writes one JSONL file per session under
//! `~/.claude/projects/<cwd-slug>/<session>.jsonl`. Provider failures are
//! marked with `isApiErrorMessage`, carry an `error` code (and sometimes an
//! `apiError`), and phrase the limit and its reset time in
//! `message.content[].text`.
//!
//! The cut reader is ported from Shepherdr's `provider_cut`
//! (`mods/tasks/bin/herdr_task/provider.py`, commit `a3f327a`, MIT); see
//! `THIRD_PARTY_NOTICES.md`.

use std::path::Path;

use super::{
    Cut, NUDGE_MARK, ReadError, RecordError, SHPRD_MARK, Scan, classify_coded, cut_incremental,
    parse_rfc3339_ms, scan_incremental, status_of, truncate, utc_year, zoned_ms,
};

/// Scan one Claude session record for errors and usage.
///
/// Only entries at or after `since_ms` are considered; the newest such error
/// wins. Malformed lines are skipped rather than failing the scan.
pub fn scan_claude(path: &Path, since_ms: u64) -> Result<Scan, ReadError> {
    scan_incremental(path, since_ms, |line, scan| {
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
        if line.get("isApiErrorMessage").and_then(|v| v.as_bool()) != Some(true) {
            return;
        }
        let error = text_of(line.get("error"));
        let api_error = text_of(line.get("apiError"));
        let text = message_text(line);
        let found = RecordError {
            kind: classify_coded(&error, api_status(line), &format!("{api_error} {text}")),
            message: truncated_message(&text, &error, &api_error),
            at_ms: Some(at),
            resets_at_ms: parse_reset(&text, at),
        };
        let newer = match &scan.last_error {
            Some(current) => found.at_ms.unwrap_or(0) >= current.at_ms.unwrap_or(0),
            None => true,
        };
        if newer {
            scan.last_error = Some(found);
        }
    })
}

/// The provider cut a Claude session ends on, or `None` when it carried on.
///
/// A line with `isApiErrorMessage` is a cut turn; a normal assistant answer
/// clears the cut but keeps the count, and a person's own message (anything but
/// shprd's carry-on) starts the count again. Sidechain lines are the agent's
/// own helpers, not its conversation, so they are ignored.
pub fn cut_claude(path: &Path) -> Result<Option<Cut>, ReadError> {
    cut_incremental(path, |line, cut, tries| {
        if line.get("isSidechain").and_then(|v| v.as_bool()) == Some(true) {
            return;
        }
        match line.get("type").and_then(|v| v.as_str()) {
            Some("assistant") => {
                if line.get("isApiErrorMessage").and_then(|v| v.as_bool()) == Some(true) {
                    *tries = tries.saturating_add(1);
                    let error = text_of(line.get("error"));
                    let api_error = text_of(line.get("apiError"));
                    let text = message_text(line);
                    let at = line
                        .get("timestamp")
                        .and_then(|v| v.as_str())
                        .and_then(parse_rfc3339_ms)
                        .unwrap_or_default();
                    let id = line
                        .get("uuid")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .or_else(|| {
                            line.get("timestamp")
                                .and_then(|v| v.as_str())
                                .map(|at| format!("claude-{at}"))
                        })
                        .unwrap_or_else(|| format!("claude-{at}"));
                    *cut = Some(Cut {
                        id,
                        kind: classify_coded(
                            &error,
                            api_status(line),
                            &format!("{api_error} {text}"),
                        ),
                        message: truncated_message(&text, &error, &api_error),
                        at_ms: at,
                        resets_at_ms: parse_reset(&text, at),
                        tries: *tries,
                    });
                } else {
                    *cut = None;
                }
            }
            Some("user") => {
                let Some(words) = user_text(line) else {
                    return;
                };
                // shprd's own lines (its news) are not a person writing: the
                // cut stands and the count goes on, so a limited worker that
                // keeps receiving news still reaches its backup (NA25).
                if words.contains(SHPRD_MARK) {
                    return;
                }
                *cut = None;
                if !words.contains(NUDGE_MARK) {
                    *tries = 0;
                }
            }
            _ => {}
        }
    })
}

/// What a person wrote in a `user` line, or `None` when it is a tool result.
fn user_text(line: &serde_json::Value) -> Option<String> {
    let content = line.get("message").and_then(|m| m.get("content"))?;
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    let parts = content.as_array()?;
    if parts
        .iter()
        .any(|part| part.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
    {
        return None;
    }
    Some(
        parts
            .iter()
            .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// The HTTP status of an error line: Claude's own `apiErrorStatus` first, then
/// a status inside `apiError`.
fn api_status(line: &serde_json::Value) -> Option<u64> {
    line.get("apiErrorStatus")
        .and_then(serde_json::Value::as_u64)
        .or_else(|| status_of(line.get("apiError")))
}

/// The string form of a JSON value, or empty when it is absent.
fn text_of(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// The first human-readable text in `message.content[]`, or empty.
fn message_text(line: &serde_json::Value) -> String {
    let content = line
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array());
    let Some(content) = content else {
        return String::new();
    };
    content
        .iter()
        .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
        .find(|t| !t.trim().is_empty())
        .unwrap_or_default()
        .to_string()
}

/// The recorded message, falling back to the error codes when Claude wrote
/// no human text.
fn truncated_message(text: &str, error: &str, api_error: &str) -> String {
    if !text.trim().is_empty() {
        return truncate(text);
    }
    let codes = format!("{error} {api_error}");
    truncate(codes.trim())
}

/// Parse `resets <Mon> <D> at <H>[:MM](am|pm) (<IANA tz>)` into epoch ms.
///
/// The year is the UTC year of the record's own timestamp, since the text
/// never carries one. Anything unparseable yields `None`.
fn parse_reset(text: &str, at_ms: u64) -> Option<u64> {
    let start = text.to_ascii_lowercase().find("resets ")? + "resets ".len();
    let tokens: Vec<&str> = text.get(start..)?.split_whitespace().collect();
    let (hour, minute) = tokens.iter().find_map(|t| parse_clock(t))?;
    let zone = tokens.iter().find_map(|t| {
        t.strip_prefix('(')?
            .strip_suffix(')')
            .or_else(|| Some(t.trim_start_matches('(')))
    })?;
    // The record's year in the zone the text names: 00:30 UTC on Jan 1 is still
    // Dec 31 in Los Angeles, and "resets Dec 31" is that year's.
    let year = zone
        .parse::<chrono_tz::Tz>()
        .ok()
        .and_then(|tz| {
            let at = chrono::DateTime::from_timestamp_millis(i64::try_from(at_ms).ok()?)?;
            Some(chrono::Datelike::year(&at.with_timezone(&tz)))
        })
        .or_else(|| utc_year(Some(at_ms)))?;
    let Some(month) = tokens.first().and_then(|t| month_number(t)) else {
        tokens.first().and_then(|t| parse_clock(t))?;
        // `resets 1:30am (tz)`: the next occurrence of that clock after the record.
        let tz: chrono_tz::Tz = zone.parse().ok()?;
        let at =
            chrono::DateTime::from_timestamp_millis(i64::try_from(at_ms).ok()?)?.with_timezone(&tz);
        let mut date = at.date_naive();
        for _ in 0..3 {
            let naive = date.and_hms_opt(hour, minute, 0)?;
            if let Some(local) = chrono::TimeZone::from_local_datetime(&tz, &naive).earliest() {
                let ms = u64::try_from(local.timestamp_millis()).ok()?;
                if ms > at_ms {
                    return Some(ms);
                }
            }
            date = date.succ_opt()?;
        }
        return None;
    };
    let day: u32 = tokens.get(1)?.trim_end_matches(',').parse().ok()?;
    let ms = zoned_ms(zone, year, month, day, hour, minute)?;
    // The text has no year: a January reset read from a December record is next year's.
    if ms + 86_400_000 < at_ms {
        return zoned_ms(zone, year + 1, month, day, hour, minute);
    }
    // And a December reset read from a record just across New Year is last year's.
    if ms > at_ms + 8 * 86_400_000 {
        return zoned_ms(zone, year - 1, month, day, hour, minute);
    }
    Some(ms)
}

/// The 1-based month number of an English three-letter abbreviation.
fn month_number(token: &str) -> Option<u32> {
    let name = token.trim_end_matches(',').to_lowercase();
    let months = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let index = months.iter().position(|m| name.starts_with(m))?;
    u32::try_from(index).ok()?.checked_add(1)
}

/// Parse `12pm` or `12:30am` into a 24-hour hour and a minute.
fn parse_clock(token: &str) -> Option<(u32, u32)> {
    let lower = token.to_lowercase();
    let (body, pm) = match (lower.strip_suffix("am"), lower.strip_suffix("pm")) {
        (Some(body), _) => (body, false),
        (_, Some(body)) => (body, true),
        _ => return None,
    };
    let (hour, minute) = match body.split_once(':') {
        Some((h, m)) => (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?),
        None => (body.parse::<u32>().ok()?, 0),
    };
    if !(1..=12).contains(&hour) || minute > 59 {
        return None;
    }
    let hour = match (hour, pm) {
        (12, false) => 0,
        (12, true) => 12,
        (h, true) => h + 12,
        (h, false) => h,
    };
    Some((hour, minute))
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
        fs::write(&path, lines.join("\n") + "\n").unwrap();
        (dir, path)
    }

    const WEEKLY_LIMIT: &str = r#"{"timestamp":"2026-10-27T06:30:00Z","isApiErrorMessage":true,"error":"rate_limit","message":{"role":"assistant","content":[{"type":"text","text":"You've hit your weekly limit · resets Oct 27 at 12pm (Asia/Saigon)"}]}}"#;
    const AUTH_FAILED: &str = r#"{"timestamp":"2026-10-27T04:00:00Z","isApiErrorMessage":true,"error":"authentication_failed","message":{"role":"assistant","content":[{"type":"text","text":"Invalid API key"}]}}"#;
    const OLD_LIMIT: &str = r#"{"timestamp":"2026-10-01T00:00:00Z","isApiErrorMessage":true,"error":"rate_limit","message":{"role":"assistant","content":[{"type":"text","text":"resets Oct 1 at 1pm (UTC)"}]}}"#;
    const NORMAL: &str = r#"{"timestamp":"2026-10-27T07:00:00Z","type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"hi"}]}}"#;

    #[test]
    fn keeps_the_latest_error_and_parses_the_reset() {
        let (_dir, path) = fixture(
            "s.jsonl",
            &[OLD_LIMIT, r#"{"broken"#, AUTH_FAILED, WEEKLY_LIMIT, NORMAL],
        );
        let scan = scan_claude(&path, 1_792_972_800_000).unwrap();
        let error = scan.last_error.unwrap();
        assert_eq!(error.kind, ErrorKind::Quota);
        assert!(error.message.contains("weekly limit"));
        assert_eq!(error.at_ms, Some(1_793_082_600_000));
        assert_eq!(error.resets_at_ms, Some(1_793_077_200_000));
        assert_eq!(scan.last_activity_ms, Some(1_793_084_400_000));
        assert!(scan.usage.is_none());
    }

    /// One Claude error line for each class the ladder acts on.
    fn error_line(code: &str, text: &str) -> String {
        format!(
            r#"{{"timestamp":"2026-10-27T06:30:00Z","type":"assistant","isApiErrorMessage":true,"error":"{code}","message":{{"role":"assistant","content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    }

    #[test]
    fn a_cut_is_classified_per_error_class() {
        let cases = [
            (
                "rate_limit",
                "Rate limit reached",
                ErrorKind::RateLimit,
                Verdict::Passing,
                "Rate limited",
            ),
            (
                "usage_limit_exceeded",
                "You've hit your weekly limit",
                ErrorKind::Quota,
                Verdict::Lasting,
                "Out of allowance",
            ),
            (
                "authentication_failed",
                "Invalid API key",
                ErrorKind::Auth,
                Verdict::Lasting,
                "Signed out",
            ),
            (
                "overloaded_error",
                "Provider overloaded",
                ErrorKind::Overloaded,
                Verdict::Passing,
                "Provider overloaded",
            ),
            (
                "invalid_request",
                "The request was not supported",
                ErrorKind::Other,
                Verdict::Lasting,
                "Provider error",
            ),
        ];
        for (code, text, kind, verdict, reason) in cases {
            let line = error_line(code, text);
            let (_dir, path) = fixture("s.jsonl", &[&line]);
            let cut = cut_claude(&path).unwrap().expect("a cut");
            assert_eq!(cut.kind, kind, "{code}");
            assert_eq!(cut.verdict(), verdict, "{code}");
            assert_eq!(cut.reason(), reason, "{code}");
            assert_eq!(cut.tries, 1, "{code}");
        }
    }

    #[test]
    fn a_later_answer_ends_the_cut() {
        let error = error_line("rate_limit", "Rate limit reached");
        let (_dir, path) = fixture("s.jsonl", &[&error, NORMAL]);
        assert!(cut_claude(&path).unwrap().is_none());
    }

    #[test]
    fn tries_count_cut_turns_since_a_person_wrote() {
        let error = error_line("overloaded_error", "Provider overloaded");
        let nudge = format!(
            r#"{{"timestamp":"2026-10-27T06:31:00Z","type":"user","message":{{"role":"user","content":[{{"type":"text","text":"Please carry on: {NUDGE_MARK} (provider overloaded)"}}]}}}}"#
        );
        let (_dir, path) = fixture("s.jsonl", &[&error, &nudge, &error]);
        assert_eq!(cut_claude(&path).unwrap().unwrap().tries, 2);

        let person = r#"{"timestamp":"2026-10-27T06:32:00Z","type":"user","message":{"role":"user","content":[{"type":"text","text":"try again"}]}}"#;
        let (_dir, path) = fixture("s.jsonl", &[&error, &nudge, &error, person, &error]);
        assert_eq!(cut_claude(&path).unwrap().unwrap().tries, 1);
    }

    #[test]
    fn a_tool_result_does_not_start_the_tries_again() {
        let error = error_line("overloaded_error", "Provider overloaded");
        let tool = r#"{"timestamp":"2026-10-27T06:31:00Z","type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ok"}]}}"#;
        let (_dir, path) = fixture("s.jsonl", &[&error, tool, &error]);
        assert_eq!(cut_claude(&path).unwrap().unwrap().tries, 2);
    }

    #[test]
    fn falls_back_to_the_api_error_code_when_no_text_is_recorded() {
        let line = r#"{"timestamp":"2026-10-27T05:00:00Z","isApiErrorMessage":true,"error":"rate_limit","apiError":"usage_limit_reached","message":{"role":"assistant","content":[]}}"#;
        let (_dir, path) = fixture("s.jsonl", &[line]);
        let scan = scan_claude(&path, 0).unwrap();
        let error = scan.last_error.unwrap();
        // An exhausted allowance outranks the passing rate-limit code.
        assert_eq!(error.kind, ErrorKind::Quota);
        assert_eq!(error.message, "rate_limit usage_limit_reached");
        assert!(error.resets_at_ms.is_none());
    }

    /// A18: a second scan reads only what was appended, and still answers for
    /// the whole record.
    #[test]
    fn a_second_scan_reads_only_what_was_appended() {
        use std::io::Write;
        let (_dir, path) = fixture("s.jsonl", &[NORMAL, NORMAL, NORMAL, "\n"]);
        let first = scan_claude(&path, 0).unwrap();
        assert!(first.last_error.is_none());
        // Rewrite the third line (past the head the cache compares) to an error
        // of the same length: a whole-file read would see it, a read of only
        // what follows the stored offset does not.
        let mut bytes = fs::read(&path).unwrap();
        let swapped = NORMAL
            .replace("\"type\":\"assistant\"", "\"isApiErrorMessage\":true")
            .into_bytes();
        let third = NORMAL.len() * 2 + 2;
        bytes.splice(third..third + NORMAL.len(), swapped);
        fs::write(&path, bytes).unwrap();
        assert!(scan_claude(&path, 0).unwrap().last_error.is_none());
        // What is appended is read.
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{WEEKLY_LIMIT}").unwrap();
        let after = scan_claude(&path, 0).unwrap();
        assert_eq!(after.last_error.unwrap().kind, ErrorKind::Quota);
        // A different cutoff is a different scan, read from the top.
        assert!(
            scan_claude(&path, 1_900_000_000_000)
                .unwrap()
                .last_activity_ms
                .is_none()
        );
    }

    #[test]
    fn ignores_everything_before_the_cutoff() {
        let (_dir, path) = fixture("s.jsonl", &[OLD_LIMIT, AUTH_FAILED]);
        let scan = scan_claude(&path, 1_792_972_800_000).unwrap();
        assert_eq!(scan.last_error.unwrap().kind, ErrorKind::Auth);
    }

    #[test]
    fn reports_a_missing_record_as_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.jsonl");
        match scan_claude(&missing, 0) {
            Err(ReadError::Io { path, .. }) => assert_eq!(path, missing),
            other => panic!("expected an io error, got {other:?}"),
        }
    }

    #[test]
    fn parses_the_reset_text_of_a_record() {
        let at = 1_793_082_600_000;
        let text = "You've hit your weekly limit · resets Oct 27 at 12pm (Asia/Saigon)";
        assert_eq!(parse_reset(text, at), Some(1_793_077_200_000));
        // A date a week before the record has no year in the text: next year's.
        assert_eq!(
            parse_reset("resets Oct 20 at 6pm (Asia/Saigon)", at),
            Some(1_824_030_000_000)
        );
        assert_eq!(parse_reset("resets someday at 9:15am (UTC)", at), None);
        // Clock only: the next 1:30am in Saigon after the record (06:30 UTC = 13:30 there).
        assert_eq!(
            parse_reset("5-hour limit · resets 1:30am (Asia/Saigon)", at),
            Some(1_793_125_800_000)
        );
        // December record, January reset: next year.
        let dec = 1_798_545_600_000; // 2026-12-29T12:00Z
        assert_eq!(
            parse_reset("resets Jan 2 at 9am (UTC)", dec),
            Some(1_798_880_400_000)
        );
        // March record, January reset (more than a day back): rolls to next year.
        let mar = 1_773_576_000_000; // 2026-03-15T12:00Z
        assert_eq!(
            parse_reset("resets Jan 2 at 9am (UTC)", mar),
            Some(1_798_880_400_000)
        );
        assert_eq!(parse_reset("resets İ 2 at 9am (UTC)", dec), None);
    }

    #[test]
    fn api_error_status_is_read_as_the_status() {
        let line = r#"{"timestamp":"2026-12-02T06:30:00Z","type":"assistant","uuid":"u1","isApiErrorMessage":true,"error":"unknown","apiErrorStatus":404,"message":{"content":[{"type":"text","text":"There's an issue with the selected model"}]}}"#;
        let (_dir, path) = fixture("s.jsonl", &[line]);
        let cut = cut_claude(&path).unwrap().expect("a cut");
        assert_eq!(cut.kind, ErrorKind::ModelNotFound);
    }

    /// A line shprd typed (its news) does not end the cut or zero its tries.
    #[test]
    fn shprd_news_does_not_clear_a_standing_cut() {
        let cut_line = r#"{"timestamp":"2026-12-02T06:30:00Z","type":"assistant","uuid":"u1","isApiErrorMessage":true,"error":"rate_limit","message":{"content":[{"type":"text","text":"You've hit your 5-hour limit \u00b7 resets 1:30am (Asia/Saigon)"}]}}"#;
        let news = format!(
            r#"{{"timestamp":"2026-12-02T06:31:00Z","type":"user","message":{{"role":"user","content":"{SHPRD_MARK} SHP-1 landed"}}}}"#
        );
        let person = r#"{"timestamp":"2026-12-02T06:32:00Z","type":"user","message":{"role":"user","content":"are you there?"}}"#;
        let (_dir, path) = fixture("s.jsonl", &[cut_line, &news]);
        let cut = cut_claude(&path).unwrap().expect("news leaves the cut");
        assert_eq!(cut.kind, ErrorKind::Quota);
        let (_dir, path) = fixture("s.jsonl", &[cut_line, &news, person]);
        assert!(
            cut_claude(&path).unwrap().is_none(),
            "a person's line clears it"
        );
    }

    /// A record 00:30 UTC on Jan 1 that says "resets Dec 31 at 11pm (LA)" is
    /// the Dec 31 just gone, not a year ahead.
    #[test]
    fn a_reset_west_of_utc_across_new_year_takes_the_zone_year() {
        let at = parse_rfc3339_ms("2027-01-01T00:30:00Z").unwrap();
        let ms = parse_reset("resets Dec 31 at 11pm (America/Los_Angeles)", at).unwrap();
        // Dec 31 2026 23:00 PST = 2027-01-01T07:00Z.
        assert_eq!(ms, parse_rfc3339_ms("2027-01-01T07:00:00Z").unwrap());
    }
}
