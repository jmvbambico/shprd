//! Readers for each CLI's conversation record.
//!
//! Every supported CLI keeps a local record of what a session did: Claude,
//! Codex and pi write JSONL, opencode and kilo write SQLite. A reader scans
//! one record for the signals the watchdog cares about — the newest provider
//! error (rate limit, allowance, auth, overload) and, where the CLI records it,
//! how much of the current usage window is spent.
//!
//! One question needs the whole tail rather than the newest error: whether a
//! turn was *cut off* and is still the last thing the record says. A normal
//! answer, a new turn or a person's message after the error means the agent
//! carried on, so there is nothing to retry. [`Cut`] is that answer, and every
//! reader has a `cut_*` function that produces it.
//!
//! A reader never fails over a single unreadable line: malformed JSONL lines
//! are skipped, so a half-written tail cannot blind the watchdog.
//!
//! The classes and the cut reading are ported from Shepherdr's
//! `provider.py` (`provider_cut`, `provider_error`, commit `a3f327a`, MIT);
//! see `THIRD_PARTY_NOTICES.md`.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, TimeZone, Utc};

pub mod claude;
pub mod codex;
pub mod locate;
pub mod pi;
pub mod sqlite;

/// What kind of provider trouble an error record describes.
///
/// The five kinds collapse into the four classes the fallback ladder acts on:
/// [`ErrorKind::RateLimit`] and [`ErrorKind::Overloaded`] pass by themselves
/// (waiting is the fix), [`ErrorKind::Quota`] and [`ErrorKind::Auth`] need a
/// different program or the person, and [`ErrorKind::Other`] is neither proven
/// passing nor one of the two reasons a backup exists for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The provider asked us to slow down (429, rate limit, too many requests).
    RateLimit,
    /// The account is out of allowance: usage limit, quota, credit or billing.
    Quota,
    /// The credentials were rejected (401/403, logged out, invalid API key).
    Auth,
    /// The provider is down or overloaded (529, 5xx, timeouts, dropped streams).
    Overloaded,
    /// The model named in the launch does not exist for this provider
    /// (`model_not_found`, a 404 on the model): a typo or a mis-split flag.
    /// Waiting cannot fix it and neither can a nudge.
    ModelNotFound,
    /// Anything else the reader could not classify.
    Other,
}

/// Whether an error passes by itself, as Shepherdr's `provider_error` decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Waiting and trying again is the fix: a rate limit or an overloaded
    /// provider.
    Passing,
    /// Waiting cannot fix it: the allowance, the login or the request itself.
    Lasting,
}

impl ErrorKind {
    /// Whether waiting can fix this kind of trouble.
    pub fn verdict(self) -> Verdict {
        match self {
            Self::RateLimit | Self::Overloaded => Verdict::Passing,
            Self::Quota | Self::Auth | Self::ModelNotFound | Self::Other => Verdict::Lasting,
        }
    }

    /// The few words a status line uses, as Shepherdr's provider reasons.
    ///
    /// Ported from Shepherdr's `provider_error` (`provider.py:35-55`); the
    /// allowance reason there also names a reset time when the text carries
    /// one, which [`Cut::resets_at_ms`] holds separately here.
    pub fn reason(self) -> &'static str {
        match self {
            Self::RateLimit => "Rate limited",
            Self::Quota => "Out of allowance",
            Self::Auth => "Signed out",
            Self::Overloaded => "Provider overloaded",
            Self::ModelNotFound => "Model not found",
            Self::Other => "Provider error",
        }
    }
}

/// A turn the model's provider cut off, as the CLI's own record ends.
///
/// Shepherdr's `provider_cut` (`provider.py:64-102`) makes the same reading:
/// the error is the last thing the record says, and `tries` counts the cut
/// turns since anyone last wrote to the agent. Herdr's own carry-on messages do
/// not reset the count ([`NUDGE_MARK`]), because they are shprd talking to
/// itself; anything else a person writes starts a fresh count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cut {
    /// A stable identity for this cut, so a nudge recorded for it is not sent
    /// twice and a new cut starts the ladder over.
    pub id: String,
    /// The provider trouble it describes.
    pub kind: ErrorKind,
    /// The provider's own words, truncated to 200 characters.
    pub message: String,
    /// When the cut happened, in epoch milliseconds.
    pub at_ms: u64,
    /// When the provider said the limit lifts, in epoch milliseconds.
    pub resets_at_ms: Option<u64>,
    /// How many cut turns there have been since a person last wrote.
    pub tries: u32,
}

impl Cut {
    /// The few words the ladder uses for this cut.
    pub fn reason(&self) -> &'static str {
        self.kind.reason()
    }

    /// Whether waiting can fix it.
    pub fn verdict(&self) -> Verdict {
        self.kind.verdict()
    }
}

/// The words in shprd's own carry-on message, so a cut after one still counts
/// as another try (Shepherdr's `NUDGE_MARK`, `provider.py:59-61`).
pub const NUDGE_MARK: &str = "cut off by the model's provider";

/// The tag shprd puts at the start of its own news and run-wide lines typed
/// into an agent's pane. Such a line is shprd talking, not a person: it neither
/// clears a standing cut nor zeroes the tries (NA25).
pub const SHPRD_MARK: &str = "[from shprd]";

/// `text` as a line shprd types into an agent: [`SHPRD_MARK`] first, once. The
/// transcript reader shows a marked user turn as a news line, never as the
/// person's own bubble, so every line the service types that is not the
/// person's goes through this.
pub fn from_shprd(text: &str) -> String {
    if text.trim_start().starts_with(SHPRD_MARK) {
        text.to_owned()
    } else {
        format!("{SHPRD_MARK} {text}")
    }
}

/// The newest provider error found in a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordError {
    /// The classified kind of the error.
    pub kind: ErrorKind,
    /// The human-readable message, truncated to its first 200 characters.
    pub message: String,
    /// When the error was recorded, in epoch milliseconds, if known.
    pub at_ms: Option<u64>,
    /// When the provider said the limit lifts, in epoch milliseconds.
    pub resets_at_ms: Option<u64>,
}

/// Usage of the current provider window, as recorded by the CLI.
#[derive(Debug, Clone, PartialEq)]
pub struct Usage {
    /// Percentage of the window already spent, `0..=100`.
    pub used_percent: f64,
    /// When the window resets, in epoch milliseconds.
    pub resets_at_ms: Option<u64>,
    /// The length of the window in minutes, when the record says.
    pub window_minutes: Option<u64>,
}

/// What a reader found in one conversation record.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scan {
    /// The newest provider error at or after the `since_ms` cutoff.
    pub last_error: Option<RecordError>,
    /// The newest usage reading at or after the `since_ms` cutoff.
    pub usage: Option<Usage>,
    /// The newest activity timestamp in the record, in epoch milliseconds.
    pub last_activity_ms: Option<u64>,
}

/// Why a record could not be read at all.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// The record exists but could not be read from disk.
    #[error("cannot read record {path}: {source}")]
    Io {
        /// The record that could not be read.
        path: PathBuf,
        /// The underlying IO failure.
        #[source]
        source: std::io::Error,
    },
    /// The record is not in the shape its CLI writes.
    #[error("record {path} is unreadable: {reason}")]
    Storage {
        /// The record that could not be read.
        path: PathBuf,
        /// What went wrong.
        reason: String,
    },
}

impl ReadError {
    /// Build a [`ReadError::Storage`] for `path` from any message.
    pub(crate) fn storage(path: &Path, reason: impl std::fmt::Display) -> Self {
        Self::Storage {
            path: path.to_path_buf(),
            reason: reason.to_string(),
        }
    }
}

/// Authentication keywords: the login is gone, which waiting cannot fix.
const AUTH: &[&str] = &[
    "authentication",
    "invalid api key",
    "authorization",
    "unauthorized",
    "please run /login",
    "login expired",
    "not logged in",
    "logged out",
    "oauth token",
    // Claude's `oauth_org_not_allowed`: "your organization has disabled Claude
    // subscription access". The login stands but cannot be used, which only
    // another program gets past.
    "oauth org not allowed",
    "disabled claude subscription access",
];
/// Rate-limit keywords: checked before the allowance group, because
/// "rate limit reached" contains "limit reached" too.
const RATE_LIMIT: &[&str] = &["rate limit", "rate_limit", "too many requests"];
/// Allowance keywords: the account has nothing left until it resets.
const QUOTA: &[&str] = &[
    "usage limit",
    "weekly limit",
    "monthly limit",
    "limit reached",
    "hit your limit",
    "-hour limit",
    "session limit",
    "quota",
    "insufficient",
    "credit",
    "billing",
    "payment",
];
/// Provider-down and timeout keywords: waiting is the fix.
const OVERLOADED: &[&str] = &[
    "overloaded",
    "at capacity",
    "timed out",
    "timeout",
    "connection",
    "network",
    "socket",
    "econn",
    "etimedout",
    "eai again",
    "epipe",
    "fetch failed",
    "stream ended",
    "stream closed",
    "stream disconnected",
    "stream error",
    "disconnect",
    "internal server error",
    "bad gateway",
    "service unavailable",
    "upstream",
    "server error",
    "try again later",
];

/// Classify an error from its code and text.
///
/// Matching is case-insensitive and ignores underscores; the groups are tried
/// in the order auth, allowance, rate limit, provider down, else
/// [`ErrorKind::Other`] — Shepherdr's order in `provider_error`
/// (`provider.py:35-55`), where an exhausted allowance outranks a passing rate
/// limit. The one collision is handled explicitly: "rate limit reached" also
/// contains the allowance words "limit reached", so that phrase only counts
/// when it is not preceded by "rate ".
pub fn classify(text: &str) -> ErrorKind {
    let normalised = text.replace('_', " ").to_lowercase();
    let hit = |needles: &[&str]| needles.iter().any(|n| normalised.contains(n));
    // One whole-token rule for every status code, read off the original text
    // (before `_` became a space), so `req_401_x` and "1.529s" are no status.
    let code = |codes: &[&str]| tokens(text).any(|token| codes.contains(&token.as_str()));
    if hit(AUTH) {
        ErrorKind::Auth
    } else if hit_allowance(&normalised)
        || (normalised.contains("limit") && normalised.contains("hit your"))
    {
        ErrorKind::Quota
    } else if code(&["401", "403"]) {
        ErrorKind::Auth
    } else if hit(RATE_LIMIT) || code(&["429"]) {
        ErrorKind::RateLimit
    } else if hit(OVERLOADED) || has_5xx(text) {
        ErrorKind::Overloaded
    } else {
        ErrorKind::Other
    }
}

/// Error codes and names the CLIs write as structured fields, mapped to a kind.
///
/// Claude writes `error` (`rate_limit`, `authentication_failed`,
/// `billing_error`, `oauth_org_not_allowed`, ...), Codex writes
/// `codex_error_info`, and opencode and kilo write `error.name`
/// (`ProviderAuthError`, `APIError`). A code is a field, not prose, so it is
/// read before the words: a reworded message must not change the kind.
/// Lowercased, `_`, `-` and spaces dropped.
const CODES: &[(&str, ErrorKind)] = &[
    ("authenticationfailed", ErrorKind::Auth),
    ("authenticationerror", ErrorKind::Auth),
    ("permissionerror", ErrorKind::Auth),
    ("oauthorgnotallowed", ErrorKind::Auth),
    ("providerautherror", ErrorKind::Auth),
    ("modelnotfound", ErrorKind::ModelNotFound),
    ("unauthorized", ErrorKind::Auth),
    ("billingerror", ErrorKind::Quota),
    ("insufficientquota", ErrorKind::Quota),
    ("usagelimitexceeded", ErrorKind::Quota),
    ("usagelimitreached", ErrorKind::Quota),
    ("quotaexceeded", ErrorKind::Quota),
    ("ratelimit", ErrorKind::RateLimit),
    ("ratelimiterror", ErrorKind::RateLimit),
    ("ratelimitexceeded", ErrorKind::RateLimit),
    ("overloadederror", ErrorKind::Overloaded),
    ("servererror", ErrorKind::Overloaded),
    ("internalservererror", ErrorKind::Overloaded),
    ("serviceunavailable", ErrorKind::Overloaded),
    ("httpconnectionfailed", ErrorKind::Overloaded),
    ("responsestreamdisconnected", ErrorKind::Overloaded),
    ("responsestreamconnectionfailed", ErrorKind::Overloaded),
];

/// Classify an error from its structured fields first, then its words.
///
/// `code` is the CLI's own error code or name and `status` an HTTP status the
/// record carries as a number. Either decides when it is one this knows; the
/// words of `text` are the fallback ([`classify`]). Two codes are refined by
/// the words: a `rate_limit` code over a message about an exhausted allowance
/// is the allowance (Claude writes `rate_limit` for "You've hit your limit"),
/// and so is a 429 that says so.
pub fn classify_coded(code: &str, status: Option<u64>, text: &str) -> ErrorKind {
    let squashed: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let words = classify(&format!("{code} {text}"));
    let by_code = CODES
        .iter()
        .find(|(known, _)| *known == squashed)
        .map(|(_, kind)| *kind);
    let by_status = status.and_then(|status| match status {
        401 | 403 => Some(ErrorKind::Auth),
        402 => Some(ErrorKind::Quota),
        // A 404 on a provider call is the model (or the route) not existing;
        // the code field decides first when there is one.
        404 => Some(ErrorKind::ModelNotFound),
        429 => Some(ErrorKind::RateLimit),
        500..=599 => Some(ErrorKind::Overloaded),
        _ => None,
    });
    match by_code.or(by_status) {
        // A limit code over allowance words is the allowance, and so is one
        // that names the time the limit lifts: a passing rate limit does not
        // print a reset clock ("reached your Opus limit · resets 3pm").
        Some(ErrorKind::RateLimit) if words == ErrorKind::Quota || announces_reset(text) => {
            ErrorKind::Quota
        }
        Some(kind) => kind,
        None => words,
    }
}

/// Whether `text` says when a limit lifts: "resets" followed, within a few
/// words, by a clock (`3pm`, `1:30am`) or a month name.
fn announces_reset(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    let Some(at) = lowered.find("resets ") else {
        return false;
    };
    lowered[at + "resets ".len()..]
        .split_whitespace()
        .take(4)
        .any(|word| {
            let word = word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != ':');
            let clock = word
                .strip_suffix("am")
                .or_else(|| word.strip_suffix("pm"))
                .is_some_and(|body| {
                    !body.is_empty() && body.chars().all(|c| c.is_ascii_digit() || c == ':')
                });
            let month = [
                "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
            ]
            .iter()
            .any(|m| word.starts_with(m) && word.len() <= 9);
            clock || month
        })
}

/// An HTTP status a JSON value carries as a number, under the names the CLIs
/// use (`status`, `statusCode`, `status_code`), at its top or under `data`.
pub(crate) fn status_of(value: Option<&serde_json::Value>) -> Option<u64> {
    let value = value?;
    let read = |value: &serde_json::Value| {
        ["status", "statusCode", "status_code"]
            .iter()
            .find_map(|key| value.get(key).and_then(serde_json::Value::as_u64))
    };
    read(value).or_else(|| value.get("data").and_then(read))
}

/// The whole tokens of `text`, lowercased: runs of letters, digits, `.`, `-`,
/// `,` and `_`, with a trailing stop trimmed ("status 401." is `401`). A number
/// inside a longer token ("1.529s", "req_401_x", "messages.512.content") is not
/// a token of its own.
fn tokens(text: &str) -> impl Iterator<Item = String> + '_ {
    text.to_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ',' | '_')))
        .map(|t| {
            t.trim_matches(|c: char| matches!(c, '.' | '-' | ',' | '_'))
                .to_owned()
        })
        .collect::<Vec<_>>()
        .into_iter()
}

/// Whether `text` carries an HTTP 5xx status as its own whole token.
///
/// The words cover the common bodies; a bare "API error 500" has none of them,
/// and treating it as "other" would give up on a provider that is simply down.
fn has_5xx(text: &str) -> bool {
    tokens(text).any(|token| {
        token.len() == 3 && token.starts_with('5') && token[1..].chars().all(|c| c.is_ascii_digit())
    })
}

/// Whether `text` names an exhausted allowance rather than a passing rate
/// limit. "limit reached" is an allowance word unless the word before it is
/// "rate", which is what separates a 429 from a spent weekly quota.
fn hit_allowance(text: &str) -> bool {
    QUOTA.iter().any(|needle| {
        let mut from = 0;
        while let Some(offset) = text[from..].find(needle) {
            let at = from + offset;
            let rate_prefixed = *needle == "limit reached" && text[..at].ends_with("rate ");
            if !rate_prefixed {
                return true;
            }
            from = at + needle.len();
        }
        false
    })
}

/// Keep the first 200 characters of `text`, on a character boundary.
pub(crate) fn truncate(text: &str) -> String {
    text.chars().take(200).collect()
}

/// The conversation so far from the record `program` wrote for `cwd`, latest
/// last, as Shepherdr's `chat_tail` builds it (`takeover.py:150-178`).
///
/// The first message is the brief the agent started with, so it is left out:
/// a backup gets its own brief instead of the outgoing agent's. Each line is
/// capped, only the last twelve are kept, and the whole tail is capped again,
/// so a pasted file cannot become the handover.
///
/// `None` when the record cannot be found or its format has no text to read
/// (the SQLite readers keep no message text in the row this module reads).
pub fn chat_tail(program: &str, at: &(impl locate::Where + ?Sized), cwd: &Path) -> Option<String> {
    let record = locate::newest_record(program, at, cwd)?;
    let said = match program {
        "claude" | "codex" | "pi" => {
            // Only what the tail keeps is held: the first person's message is the
            // brief and is never kept, and only the last twelve entries after it
            // are. A pass reads the lines appended since the last one, so a long
            // session costs its new bytes, not its whole length (NA18, A18).
            let kept = fold_appended(tail_cache(), &record, 0, |line, tail: &mut TailProgress| {
                if let Some((person, words)) = conversation_line(program, line)
                    && !words.trim().is_empty()
                {
                    if person {
                        if tail.last_person.as_deref() == Some(words.as_str()) {
                            return;
                        }
                        tail.last_person = Some(words.clone());
                    }
                    if person && !tail.brief_seen {
                        tail.brief_seen = true;
                        return;
                    }
                    if tail.said.len() == TAIL_ENTRIES {
                        tail.said.pop_front();
                    }
                    tail.said.push_back((person, words));
                }
            })
            .ok()?;
            kept.said
        }
        "opencode" | "kilo" => return sqlite::chat_tail_sqlite(&record, cwd).ok(),
        _ => return None,
    };
    // The brief is already left out above.
    Some(render_tail(said.into_iter().collect()))
}

/// How many conversation entries the handover's chat tail keeps.
const TAIL_ENTRIES: usize = 12;

/// Renders entries whose brief is already gone: the last twelve, each capped,
/// the whole capped again.
fn render_tail(said: Vec<(bool, String)>) -> String {
    let tail: Vec<String> = said
        .iter()
        .map(|(person, words)| {
            format!(
                "{}: {}",
                if *person { "person" } else { "agent" },
                words.chars().take(2000).collect::<String>().trim()
            )
        })
        .collect();
    let start = tail.len().saturating_sub(TAIL_ENTRIES);
    let mut text = tail[start..].join("\n\n");
    while text.chars().count() > 12_000 {
        match text.split_once("\n\n") {
            Some((_, rest)) => text = rest.to_string(),
            None => {
                let skip = text.chars().count() - 12_000;
                text = text.chars().skip(skip).collect();
            }
        }
    }
    text
}

/// Whether a record line is a person speaking, and its words, for the CLI
/// formats whose text lives in JSONL.
fn conversation_line(program: &str, line: &serde_json::Value) -> Option<(bool, String)> {
    match program {
        "claude" => {
            if line.get("isSidechain").and_then(|v| v.as_bool()) == Some(true) {
                return None;
            }
            match line.get("type").and_then(|v| v.as_str()) {
                Some("assistant")
                    if line.get("isApiErrorMessage").and_then(|v| v.as_bool()) != Some(true) =>
                {
                    Some((false, message_words(line.get("message"))))
                }
                Some("user") => {
                    let content = line.get("message").and_then(|m| m.get("content"))?;
                    if content.as_array().is_some_and(|parts| {
                        parts.iter().any(|part| {
                            part.get("type").and_then(|t| t.as_str()) == Some("tool_result")
                        })
                    }) {
                        return None;
                    }
                    Some((true, value_words(content)))
                }
                _ => None,
            }
        }
        "codex" => {
            let payload = line.get("payload")?;
            match (
                line.get("type").and_then(|v| v.as_str()),
                payload.get("type").and_then(|v| v.as_str()),
            ) {
                (Some("response_item"), _)
                    if payload.get("role").and_then(|v| v.as_str()) == Some("assistant") =>
                {
                    Some((false, value_words(payload.get("content")?)))
                }
                (Some("response_item"), _)
                    if payload.get("role").and_then(|v| v.as_str()) == Some("user") =>
                {
                    Some((true, value_words(payload.get("content")?)))
                }
                (Some("event_msg"), Some("user_message")) => Some((
                    true,
                    payload
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                )),
                _ => None,
            }
        }
        "pi" => {
            let message = line.get("message")?;
            match message.get("role").and_then(|v| v.as_str()) {
                Some("assistant") => Some((false, value_words(message.get("content")?))),
                Some("user") => Some((true, value_words(message.get("content")?))),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The text of a message object's `content`.
fn message_words(message: Option<&serde_json::Value>) -> String {
    message
        .and_then(|message| message.get("content"))
        .map(value_words)
        .unwrap_or_default()
}

/// The words of a content value, whether it is a string or a list of parts.
fn value_words(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(|v| v.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Parse an RFC 3339 timestamp into epoch milliseconds.
///
/// `None` for anything unparseable, so one odd timestamp cannot abort a scan.
pub(crate) fn parse_rfc3339_ms(text: &str) -> Option<u64> {
    let parsed = DateTime::parse_from_rfc3339(text).ok()?;
    u64::try_from(parsed.timestamp_millis()).ok()
}

/// Convert epoch seconds, as some records write them, into milliseconds.
pub(crate) fn secs_to_ms(secs: i64) -> Option<u64> {
    u64::try_from(secs).ok().map(|s| s.saturating_mul(1000))
}

/// Run `f` over every JSON line of `path`, skipping blank and malformed lines.
pub(crate) fn each_json_line(
    path: &Path,
    mut f: impl FnMut(&serde_json::Value),
) -> Result<(), ReadError> {
    use std::io::{BufRead, BufReader};
    let io = |source| ReadError::Io {
        path: path.to_path_buf(),
        source,
    };
    // Streamed one line at a time: the whole record is never held in memory,
    // so a 50 MB session costs a line's buffer, not 50 MB.
    let mut reader = BufReader::with_capacity(64 * 1024, std::fs::File::open(path).map_err(io)?);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).map_err(io)? == 0 {
            break;
        }
        let Ok(text) = std::str::from_utf8(&line) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(text) {
            f(&value);
        }
    }
    Ok(())
}

/// Where a cut reader stopped in one record, so the next pass reads only what
/// was appended since.
#[derive(Clone, Default)]
struct CutProgress {
    inode: u64,
    offset: u64,
    tries: u32,
    cut: Option<Cut>,
}

/// Progress per record path; bounded so a long-lived process cannot grow it.
fn cut_cache() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, CutProgress>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, CutProgress>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The most records whose progress is kept.
const CUT_CACHE_CAP: usize = 256;

/// Fold the lines of `path` appended since the last pass through `step`, and
/// return the cut the record ends on.
///
/// `step` gets each JSON line with the running `(cut, tries)`. Progress is kept
/// per path as `(inode, offset, tries, cut)`; it restarts from the top when the
/// file shrinks or its inode changes (a new newest file). A half-written last
/// line is left for the next pass.
pub(crate) fn cut_incremental(
    path: &Path,
    mut step: impl FnMut(&serde_json::Value, &mut Option<Cut>, &mut u32),
) -> Result<Option<Cut>, ReadError> {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};
    use std::os::unix::fs::MetadataExt;
    let io = |source| ReadError::Io {
        path: path.to_path_buf(),
        source,
    };
    let file = std::fs::File::open(path).map_err(io)?;
    let meta = file.metadata().map_err(io)?;
    let kept = cut_cache()
        .lock()
        .ok()
        .and_then(|mut cache| cache.remove(path));
    let mut progress = match kept {
        Some(p) if p.inode == meta.ino() && p.offset <= meta.len() => p,
        _ => CutProgress {
            inode: meta.ino(),
            ..CutProgress::default()
        },
    };
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    reader.seek(SeekFrom::Start(progress.offset)).map_err(io)?;
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).map_err(io)? == 0 {
            break;
        }
        let complete = line.last() == Some(&b'\n');
        let parsed = std::str::from_utf8(&line)
            .ok()
            .filter(|text| !text.trim().is_empty())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
        if !complete && parsed.is_none() {
            // Still being written: read it again next pass.
            break;
        }
        progress.offset += line.len() as u64;
        if let Some(value) = parsed {
            step(&value, &mut progress.cut, &mut progress.tries);
        }
    }
    let mut out = progress.cut.clone();
    if let Some(cut) = &mut out {
        cut.tries = cut.tries.max(1);
    }
    if let Ok(mut cache) = cut_cache().lock() {
        if cache.len() >= CUT_CACHE_CAP {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), progress);
    }
    Ok(out)
}

/// Where an incremental reader stopped in one record, with what it had found.
#[derive(Clone, Default)]
struct Progress<S> {
    inode: u64,
    offset: u64,
    /// The reader's own key (a scan's `since_ms`); a different key starts over.
    key: u64,
    /// The record's first bytes, so a file rewritten in place is read afresh.
    head: Vec<u8>,
    found: S,
}

/// Progress per record path, bounded like [`cut_cache`].
type ProgressCache<S> = std::sync::Mutex<std::collections::HashMap<PathBuf, Progress<S>>>;

fn scan_cache() -> &'static ProgressCache<Scan> {
    static CACHE: std::sync::OnceLock<ProgressCache<Scan>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// What the chat tail keeps of one record: whether its brief was passed, and
/// the last entries after it.
#[derive(Clone, Default)]
struct TailProgress {
    brief_seen: bool,
    /// The last person's words, so a Codex line recorded twice (as a
    /// `response_item` and as an `event_msg`) is kept once.
    last_person: Option<String>,
    said: std::collections::VecDeque<(bool, String)>,
}

fn tail_cache() -> &'static ProgressCache<TailProgress> {
    static CACHE: std::sync::OnceLock<ProgressCache<TailProgress>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

#[cfg(test)]
thread_local! {
    /// Bytes of complete lines [`fold_appended`] has stepped over on this thread.
    static BYTES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many leading bytes tell one record from another written over it.
const SCAN_HEAD: usize = 256;

/// Fold the lines of `path` appended since the last pass through `step`, and
/// return what has been found over the whole record.
///
/// Progress is kept per path as `(inode, offset, key, head)` and restarts from
/// the top when the file shrinks, its inode or opening bytes change, or `key`
/// differs. A half-written last line is left for the next pass, even when it
/// parses.
fn fold_appended<S: Clone + Default>(
    cache: &ProgressCache<S>,
    path: &Path,
    key: u64,
    mut step: impl FnMut(&serde_json::Value, &mut S),
) -> Result<S, ReadError> {
    use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
    use std::os::unix::fs::MetadataExt;
    let io = |source| ReadError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut file = std::fs::File::open(path).map_err(io)?;
    let meta = file.metadata().map_err(io)?;
    let mut head = vec![0u8; SCAN_HEAD.min(usize::try_from(meta.len()).unwrap_or(SCAN_HEAD))];
    file.read_exact(&mut head).map_err(io)?;
    let kept = cache.lock().ok().and_then(|mut cache| cache.remove(path));
    let mut progress = match kept {
        Some(p)
            if p.inode == meta.ino()
                && p.offset <= meta.len()
                && p.key == key
                && head.starts_with(&p.head) =>
        {
            p
        }
        _ => Progress {
            inode: meta.ino(),
            key,
            ..Progress::default()
        },
    };
    progress.head = head;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    reader.seek(SeekFrom::Start(progress.offset)).map_err(io)?;
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).map_err(io)? == 0 {
            break;
        }
        // A half-written last line is left for the next pass, even when the
        // text so far happens to parse.
        if line.last() != Some(&b'\n') {
            break;
        }
        #[cfg(test)]
        BYTES_READ.with(|n| n.set(n.get() + line.len() as u64));
        progress.offset += line.len() as u64;
        let parsed = std::str::from_utf8(&line)
            .ok()
            .filter(|text| !text.trim().is_empty())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
        if let Some(value) = parsed {
            step(&value, &mut progress.found);
        }
    }
    let out = progress.found.clone();
    if let Ok(mut cache) = cache.lock() {
        if cache.len() >= CUT_CACHE_CAP {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), progress);
    }
    Ok(out)
}

/// Fold the lines of `path` appended since the last pass through `step` into a
/// [`Scan`], and return the scan of the whole record (A18).
pub(crate) fn scan_incremental(
    path: &Path,
    since_ms: u64,
    step: impl FnMut(&serde_json::Value, &mut Scan),
) -> Result<Scan, ReadError> {
    fold_appended(scan_cache(), path, since_ms, step)
}

/// Resolve a wall-clock time in the IANA zone `tz` to epoch milliseconds.
///
/// An ambiguous local time (the hour a DST change repeats) resolves to its
/// earliest occurrence; a time that never happens resolves to `None`.
pub(crate) fn zoned_ms(
    tz: &str,
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
) -> Option<u64> {
    let zone: chrono_tz::Tz = tz.parse().ok()?;
    let naive = chrono::NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hour, minute, 0)?;
    let local = zone.from_local_datetime(&naive).earliest()?;
    u64::try_from(local.timestamp_millis()).ok()
}

/// The UTC year of an epoch-millisecond timestamp, for records that omit it.
pub(crate) fn utc_year(at_ms: Option<u64>) -> Option<i32> {
    let at = i64::try_from(at_ms?).ok()?;
    Some(DateTime::<Utc>::from_timestamp_millis(at)?.year())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    #[test]
    fn model_not_found_is_its_own_class_not_provider_error() {
        // Seq 1727-1741 of the 2026-12-02 audit: Claude's record for a launch
        // with the model `opus --effort high`.
        let text = "There's an issue with the selected model (opus --effort high). It may not exist or you may not have access to it.";
        let kind = classify_coded("model_not_found", Some(404), text);
        assert_eq!(kind, ErrorKind::ModelNotFound);
        assert_eq!(kind.reason(), "Model not found");
        assert_eq!(kind.verdict(), Verdict::Lasting);
        // The status alone, with no code, is enough.
        assert_eq!(
            classify_coded("", Some(404), "not found"),
            ErrorKind::ModelNotFound
        );
    }

    #[test]
    fn a_structured_code_decides_before_the_words() {
        // A28: the field is read first, the words only refine a limit code.
        assert_eq!(
            classify_coded("authentication_failed", None, "something happened"),
            ErrorKind::Auth
        );
        assert_eq!(classify_coded("billing_error", None, ""), ErrorKind::Quota);
        assert_eq!(
            classify_coded("ProviderAuthError", None, "nope"),
            ErrorKind::Auth
        );
        assert_eq!(
            classify_coded("APIError", Some(429), "slow down"),
            ErrorKind::RateLimit
        );
        assert_eq!(
            classify_coded("APIError", Some(503), "x"),
            ErrorKind::Overloaded
        );
        assert_eq!(classify_coded("APIError", Some(401), "x"), ErrorKind::Auth);
        assert_eq!(
            classify_coded("rate_limit", None, "You've hit your limit"),
            ErrorKind::Quota
        );
        assert_eq!(
            classify_coded("rate_limit", None, "slow down please"),
            ErrorKind::RateLimit
        );
        // An unknown code falls back to the words.
        assert_eq!(
            classify_coded("whatever", None, "Overloaded"),
            ErrorKind::Overloaded
        );
    }

    #[test]
    fn an_organisation_that_disabled_subscription_access_is_signed_out() {
        // A16: seen on this machine; a backup, not the person, is the answer.
        assert_eq!(classify("oauth_org_not_allowed"), ErrorKind::Auth);
        assert_eq!(
            classify("Your organization has disabled Claude subscription access"),
            ErrorKind::Auth
        );
        assert_eq!(
            classify_coded("oauth_org_not_allowed", None, ""),
            ErrorKind::Auth
        );
    }

    use super::*;

    fn err_line(n: u32) -> String {
        format!(
            r#"{{"type":"assistant","isApiErrorMessage":true,"uuid":"u{n}","timestamp":"2026-01-01T00:00:0{n}Z","error":"rate_limit","message":{{"content":[{{"text":"rate limit"}}]}}}}"#
        )
    }

    #[test]
    fn a_cut_pass_reads_only_what_was_appended() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, format!("{}\n", err_line(1))).unwrap();
        let first = cut_claude_for_test(&path).unwrap().unwrap();
        assert_eq!((first.id.as_str(), first.tries), ("u1", 1));
        // Half a line is left for the next pass.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        let second = err_line(2);
        f.write_all(&second.as_bytes()[..20]).unwrap();
        assert_eq!(cut_claude_for_test(&path).unwrap().unwrap().id, "u1");
        f.write_all(&second.as_bytes()[20..]).unwrap();
        f.write_all(b"\n").unwrap();
        let third = cut_claude_for_test(&path).unwrap().unwrap();
        assert_eq!((third.id.as_str(), third.tries), ("u2", 2));
        // A shorter file starts over.
        std::fs::write(&path, format!("{}\n", err_line(3))).unwrap();
        let fourth = cut_claude_for_test(&path).unwrap().unwrap();
        assert_eq!((fourth.id.as_str(), fourth.tries), ("u3", 1));
    }

    fn cut_claude_for_test(path: &Path) -> Result<Option<Cut>, ReadError> {
        claude::cut_claude(path)
    }

    #[test]
    fn a_five_hour_limit_is_quota_and_numbers_are_not_codes() {
        assert_eq!(
            classify("You've hit your 5-hour limit · resets 1:30am (Asia/Saigon)"),
            ErrorKind::Quota
        );
        assert_eq!(
            classify("rate_limit Limit 40000, Used 34012, Requested 7403. try again in 1.401s"),
            ErrorKind::RateLimit
        );
        assert_eq!(classify("HTTP 401"), ErrorKind::Auth);
        assert_eq!(classify("status 401."), ErrorKind::Auth);
        assert_eq!(
            classify("rate_limit try again in 1.401s"),
            ErrorKind::RateLimit
        );
        assert_eq!(
            classify("rate_limit request id req-401-abc"),
            ErrorKind::RateLimit
        );
    }

    #[test]
    fn classifies_rate_limit_words() {
        assert_eq!(classify("rate_limit"), ErrorKind::RateLimit);
        assert_eq!(classify("Error 429: slow down"), ErrorKind::RateLimit);
        assert_eq!(classify("rate limit reached"), ErrorKind::RateLimit);
        assert_eq!(classify("too many requests"), ErrorKind::RateLimit);
    }

    #[test]
    fn an_allowance_is_not_a_rate_limit() {
        assert_eq!(classify("usage_limit_reached"), ErrorKind::Quota);
        assert_eq!(classify("You've hit your weekly limit"), ErrorKind::Quota);
        assert_eq!(classify("insufficient credit"), ErrorKind::Quota);
        assert_eq!(classify("billing problem"), ErrorKind::Quota);
        assert_eq!(classify("credit balance too low"), ErrorKind::Quota);
    }

    #[test]
    fn classifies_auth_overload_and_other() {
        assert_eq!(classify("authentication_failed"), ErrorKind::Auth);
        assert_eq!(classify("401: bad token"), ErrorKind::Auth);
        assert_eq!(classify("you are not logged in"), ErrorKind::Auth);
        assert_eq!(classify("Overloaded"), ErrorKind::Overloaded);
        assert_eq!(classify("Request timed out."), ErrorKind::Overloaded);
        assert_eq!(classify("connection reset by peer"), ErrorKind::Overloaded);
        assert_eq!(classify("API error 500"), ErrorKind::Overloaded);
        assert_eq!(classify("status 503"), ErrorKind::Overloaded);
        assert_eq!(classify("invalid_request"), ErrorKind::Other);
    }

    #[test]
    fn a_chat_tail_skips_the_brief_and_keeps_the_conversation() {
        let home = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/worktree");
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
            cwd,
        );
        let dir = home.path().join(".claude").join("projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let lines = [
            r#"{"timestamp":"2026-10-27T06:00:00Z","type":"user","message":{"role":"user","content":[{"type":"text","text":"the brief"}]}}"#,
            r#"{"timestamp":"2026-10-27T06:01:00Z","type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"I am halfway"}]}}"#,
            r#"{"timestamp":"2026-10-27T06:02:00Z","type":"user","message":{"role":"user","content":[{"type":"text","text":"carry on"}]}}"#,
        ]
        .join("\n")
            + "\n";
        std::fs::write(dir.join("s.jsonl"), lines).unwrap();
        let tail = chat_tail("claude", home.path(), cwd).expect("a tail");
        assert!(!tail.contains("the brief"), "{tail}");
        assert!(tail.contains("agent: I am halfway"), "{tail}");
        assert!(tail.contains("person: carry on"), "{tail}");
    }

    #[test]
    fn a_codex_response_item_user_line_is_a_person_in_the_chat_tail() {
        let line: serde_json::Value = serde_json::from_str(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"try again"}]}}"#,
        )
        .unwrap();
        assert_eq!(
            conversation_line("codex", &line),
            Some((true, "try again".to_string()))
        );
    }

    #[test]
    fn a_partial_last_line_that_parses_waits_for_its_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, "{\"n\":1}\n{\"n\":2}").unwrap();
        let mut seen = Vec::new();
        scan_incremental(&path, 0, |line, _| seen.push(line["n"].as_i64())).unwrap();
        assert_eq!(seen, vec![Some(1)], "the unfinished line was read early");
        std::fs::write(&path, "{\"n\":1}\n{\"n\":2}\n").unwrap();
        let mut seen = Vec::new();
        scan_incremental(&path, 0, |line, _| seen.push(line["n"].as_i64())).unwrap();
        assert_eq!(seen, vec![Some(2)], "the finished line is read once");
    }

    /// A18: a second pass over a grown record steps over the new lines only
    /// (before: every line of the file, on every pass).
    #[test]
    fn a_second_pass_reads_only_the_appended_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.jsonl");
        let mut text = String::new();
        for n in 0..5000 {
            text.push_str(&format!("{{\"n\":{n}}}\n"));
        }
        std::fs::write(&path, &text).unwrap();
        let mut steps = 0;
        scan_incremental(&path, 0, |_, _| steps += 1).unwrap();
        assert_eq!(steps, 5000);
        text.push_str("{\"n\":5000}\n{\"n\":5001}\n");
        std::fs::write(&path, &text).unwrap();
        let mut steps = 0;
        scan_incremental(&path, 0, |_, _| steps += 1).unwrap();
        assert_eq!(steps, 2, "only the two appended lines are read");
    }

    /// A18/NA18 for `chat_tail` itself: on a large transcript, a second pass
    /// reads only the bytes appended since the first. Before, `chat_tail` ran
    /// `each_json_line` over the whole file on every pass (the same byte count
    /// as pass 1, measured below as `whole`).
    #[test]
    fn a_second_chat_tail_pass_reads_only_the_appended_bytes() {
        let home = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/worktree-bytes");
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
            cwd,
        );
        let dir = home.path().join(".claude").join("projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let line = |role: &str, text: &str| {
            format!(
                "{{\"type\":\"{role}\",\"message\":{{\"role\":\"{role}\",\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}\n"
            )
        };
        let path = dir.join("s.jsonl");
        let mut text = line("user", "the brief");
        for n in 0..5000 {
            text.push_str(&line(
                "assistant",
                &format!("message number {n} {}", "x".repeat(60)),
            ));
        }
        std::fs::write(&path, &text).unwrap();
        let total = text.len() as u64;

        BYTES_READ.with(|n| n.set(0));
        chat_tail("claude", home.path(), cwd).unwrap();
        let first = BYTES_READ.with(|n| n.get());
        assert_eq!(first, total, "the first pass reads the whole record once");

        let appended = line("assistant", "fresh one") + &line("assistant", "fresh two");
        text.push_str(&appended);
        std::fs::write(&path, &text).unwrap();
        BYTES_READ.with(|n| n.set(0));
        let tail = chat_tail("claude", home.path(), cwd).unwrap();
        let second = BYTES_READ.with(|n| n.get());
        eprintln!("chat_tail bytes read: pass 1 {first}, pass 2 {second}");
        assert!(tail.contains("fresh two"), "{tail}");
        assert_eq!(
            second,
            appended.len() as u64,
            "the second pass reads {second} of {} bytes (before: all of them)",
            text.len()
        );
    }

    #[test]
    fn the_chat_tail_follows_a_growing_record_without_rereading_it() {
        let home = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/worktree-grow");
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
            cwd,
        );
        let dir = home.path().join(".claude").join("projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let line = |role: &str, text: &str| {
            format!(
                "{{\"type\":\"{role}\",\"message\":{{\"role\":\"{role}\",\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}\n"
            )
        };
        let path = dir.join("s.jsonl");
        let mut text = line("user", "the brief") + &line("assistant", "first");
        std::fs::write(&path, &text).unwrap();
        let tail = chat_tail("claude", home.path(), cwd).unwrap();
        assert!(
            tail.contains("agent: first") && !tail.contains("the brief"),
            "{tail}"
        );
        text.push_str(&line("assistant", "second"));
        std::fs::write(&path, &text).unwrap();
        let tail = chat_tail("claude", home.path(), cwd).unwrap();
        assert!(
            tail.contains("agent: first") && tail.contains("agent: second"),
            "{tail}"
        );
        assert!(!tail.contains("the brief"), "{tail}");
    }

    #[test]
    fn a_long_chat_keeps_only_the_last_twelve_entries_after_the_brief() {
        let home = tempfile::tempdir().unwrap();
        let cwd = Path::new("/tmp/worktree-long");
        let slug = shprd_agents::transcript::cwd_slug(
            shprd_agents::spec::TranscriptFormat::ClaudeJsonl,
            cwd,
        );
        let dir = home.path().join(".claude").join("projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        let mut lines = vec![
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"the brief"}]}}"#.to_string(),
        ];
        for n in 0..40 {
            lines.push(format!(
                r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"said {n}"}}]}}}}"#
            ));
        }
        std::fs::write(dir.join("s.jsonl"), lines.join("\n") + "\n").unwrap();
        let tail = chat_tail("claude", home.path(), cwd).expect("a tail");
        assert!(!tail.contains("the brief"), "{tail}");
        assert!(!tail.contains("said 27"), "{tail}");
        assert!(tail.contains("said 28"), "{tail}");
        assert!(tail.contains("agent: said 39"), "{tail}");
        assert_eq!(tail.matches("agent: ").count(), 12, "{tail}");
    }

    #[test]
    fn the_verdict_and_reason_of_each_class() {
        for (kind, verdict, reason) in [
            (ErrorKind::RateLimit, Verdict::Passing, "Rate limited"),
            (
                ErrorKind::Overloaded,
                Verdict::Passing,
                "Provider overloaded",
            ),
            (ErrorKind::Quota, Verdict::Lasting, "Out of allowance"),
            (ErrorKind::Auth, Verdict::Lasting, "Signed out"),
            (ErrorKind::Other, Verdict::Lasting, "Provider error"),
        ] {
            assert_eq!(kind.verdict(), verdict, "{kind:?}");
            assert_eq!(kind.reason(), reason, "{kind:?}");
        }
    }

    #[test]
    fn truncates_messages_to_two_hundred_chars() {
        let long = "é".repeat(500);
        assert_eq!(truncate(&long).chars().count(), 200);
        assert_eq!(truncate("short"), "short");
    }

    /// A7: a status code is a whole token, whatever sits around it.
    #[test]
    fn a_status_code_inside_a_longer_token_is_no_status() {
        assert_eq!(classify("request req_401_x failed"), ErrorKind::Other);
        assert_eq!(classify("took 1.529s then stopped"), ErrorKind::Other);
        assert_eq!(
            classify("messages.512.content is invalid"),
            ErrorKind::Other
        );
        assert_eq!(classify("status 401."), ErrorKind::Auth);
        assert_eq!(classify("API error 503"), ErrorKind::Overloaded);
        assert_eq!(classify("HTTP 429 slow down"), ErrorKind::RateLimit);
    }

    /// NA25: a `rate_limit` that prints when it lifts is the allowance.
    #[test]
    fn a_rate_limit_with_a_reset_clock_is_quota() {
        assert_eq!(
            classify_coded(
                "rate_limit",
                None,
                "You've reached your Opus limit \u{b7} resets 3pm"
            ),
            ErrorKind::Quota
        );
        assert_eq!(
            classify_coded("rate_limit", None, "slow down, try shortly"),
            ErrorKind::RateLimit
        );
        // The HTTP status Claude writes is `apiErrorStatus`; a 402 is billing.
        assert_eq!(
            classify_coded("", Some(402), "payment needed"),
            ErrorKind::Quota
        );
    }
}
