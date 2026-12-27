//! shprd's own updates: is a newer release out, and may shprd upgrade itself.
//!
//! Everything that decides is pure and tested here; what touches the machine
//! (the request to GitHub, `brew upgrade` or the release-tarball swap, the restart) comes in through the
//! [`Source`] and [`Installer`] seams the binary supplies.
//!
//! - **The check** reads the releases of the project's GitHub repository, picks
//!   the newest one a person should be offered (a pre-release only when the
//!   installed version is itself a pre-release) and compares it with the
//!   installed version ([`Version`]). It runs at most once a day ([`due`]) and
//!   on *Check now*. A failed check is recorded as a failure with its time; it
//!   is never read as "up to date". Nothing is sent beyond the request itself.
//! - **Auto-update** is `updates.auto`, off unless the person turned it on.
//!   [`decide`] is its whole rule: off only tells; on upgrades when a newer
//!   release exists, the install is one shprd knows how to upgrade (Homebrew's, or a
//!   release download it replaces from the next release's tarball, renaming
//!   each staged binary over the live one so shprd is never missing from its
//!   path) and no task is working; any other install only notifies, saying why,
//!   and work running defers the upgrade, saying so.
//!
//! The last check is kept in `updates.json` in the state directory, so the page
//! and the status row read the same answer across restarts.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use shprd_api::dto::UpdatesDto;
use shprd_core::settings::Loaded;

/// The project's releases on GitHub, newest first, as the API lists them.
pub const RELEASES_URL: &str = "https://api.github.com/repos/jmvbambico/shprd/releases?per_page=30";

/// The project's releases feed on github.com: not the API, so not under the
/// API's rate limit. What a check falls back to while the API is limiting it.
pub const RELEASES_FEED_URL: &str = "https://github.com/jmvbambico/shprd/releases.atom";

/// How long a limit is waited out when GitHub does not say when it ends.
pub const DEFAULT_LIMIT_WAIT_MS: u64 = 60 * 60 * 1000;

/// Where a release's notes live, before its tag.
pub const NOTES_URL_BASE: &str = "https://github.com/jmvbambico/shprd/releases/tag/";

/// One day: the most often shprd asks GitHub on its own.
pub const CHECK_EVERY_MS: u64 = 24 * 60 * 60 * 1000;

/// What the page says while auto-update is off and a release is waiting.
pub const HINT_AUTO_OFF: &str =
    "Auto-update is off. Turn it on in Settings > Updates to upgrade by itself.";

/// What the page says when work running keeps an upgrade back.
pub const WAIT_WORKING: &str =
    "Not upgrading while a task is working. shprd will upgrade when none is.";

/// What the page says when this install is not one shprd can upgrade.
pub const NOT_UPGRADABLE: &str = "shprd was not installed with Homebrew or from a release \
     download, so it cannot upgrade itself. Upgrade it the way you installed it.";

/// What the page says on a platform shprd cannot upgrade itself on yet.
pub const NOT_ON_THIS_OS: &str = "shprd cannot upgrade itself on this system yet. \
     Upgrade it the way you installed it.";

/// Where a release's files are downloaded from, before the tag.
pub const DOWNLOAD_URL_BASE: &str = "https://github.com/jmvbambico/shprd/releases/download/";

/// The checksum file every release carries, listing each tarball.
pub const SUMS_FILE: &str = "SHA256SUMS";

/// The receipt's file name: written next to `shprd` by whatever installed it
/// from a release download (the install script, or an earlier self-upgrade).
pub const RECEIPT_FILE: &str = "shprd-install.json";

/// One part of a pre-release tag: numbers sort below words, as semver says.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Ident {
    Num(u64),
    Word(String),
}

/// A release version, ordered the way semver orders it. Build metadata
/// (`+3.gabc1234`, what a build between tags carries) is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    core: [u64; 3],
    pre: Vec<Ident>,
}

impl Version {
    /// Reads `1.2.3`, `v1.2.3`, `1.2.3-alpha.2` and `1.2.3-alpha.2+4.gabc`;
    /// anything else is `None`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let text = text.split('+').next().unwrap_or(text);
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let mut parts = core.split('.');
        let mut numbers = [0u64; 3];
        for slot in &mut numbers {
            *slot = parts.next()?.parse().ok()?;
        }
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some("") => return None,
            Some(pre) => pre
                .split('.')
                .map(|part| match part.parse::<u64>() {
                    Ok(number) => Ident::Num(number),
                    Err(_) => Ident::Word(part.to_owned()),
                })
                .collect(),
        };
        Some(Self { core: numbers, pre })
    }

    /// Whether this is a pre-release (`-alpha.2`).
    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core.cmp(&other.core).then_with(|| {
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                // A release is newer than its own pre-releases.
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The release a check offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Latest {
    /// Its version without the `v`.
    pub version: String,
    /// Its git tag, as GitHub names it.
    pub tag: String,
}

#[derive(Deserialize)]
struct Entry {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
}

/// The newest release in GitHub's `releases` answer that `installed` may be
/// offered: never a draft, and a pre-release only when `installed` is one.
///
/// `Ok(None)` is a list with nothing to offer; an answer that is not a list of
/// releases is an error.
pub fn pick_latest(json: &str, installed: &Version) -> Result<Option<Latest>, String> {
    let entries: Vec<Entry> = serde_json::from_str(json)
        .map_err(|err| format!("GitHub's answer is not a list of releases: {err}"))?;
    let mut best: Option<(Version, Latest)> = None;
    for entry in entries {
        if entry.draft {
            continue;
        }
        let Some(version) = Version::parse(&entry.tag_name) else {
            continue;
        };
        if (entry.prerelease || version.is_prerelease()) && !installed.is_prerelease() {
            continue;
        }
        if best.as_ref().is_none_or(|(top, _)| version > *top) {
            let text = entry.tag_name.trim().trim_start_matches('v').to_owned();
            best = Some((
                version,
                Latest {
                    version: text,
                    tag: entry.tag_name.trim().to_owned(),
                },
            ));
        }
    }
    Ok(best.map(|(_, latest)| latest))
}

/// Whether `latest` is newer than `installed`.
pub fn is_newer(installed: &str, latest: &str) -> bool {
    match (Version::parse(installed), Version::parse(latest)) {
        (Some(installed), Some(latest)) => latest > installed,
        _ => false,
    }
}

/// How this shprd was installed, as far as upgrading it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Install {
    /// Homebrew's binary: `brew upgrade shprd` replaces it.
    Homebrew,
    /// A release tarball unpacked by the install script (or by an earlier
    /// self-upgrade): recognised by its [`Receipt`]; shprd replaces it from the
    /// next release's tarball.
    Download,
    /// Anything else (a package manager, `cargo install`, a hand build): shprd
    /// does not know how to upgrade it.
    Other,
}

/// What an auto-update pass does about a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// No newer release: nothing to do.
    Nothing,
    /// Auto-update is off: the notice and the hint only.
    Hint,
    /// This install cannot be upgraded by shprd: notify, saying why.
    Cannot,
    /// A task is working: not now.
    Wait,
    /// Upgrade, then restart.
    Upgrade,
}

/// The auto-update rule: what to do given the setting, whether a newer release
/// exists, how shprd was installed and whether a task is working.
pub fn decide(auto: bool, newer: bool, install: Install, working: bool) -> Action {
    if !newer {
        Action::Nothing
    } else if !auto {
        Action::Hint
    } else if install == Install::Other {
        Action::Cannot
    } else if working {
        Action::Wait
    } else {
        Action::Upgrade
    }
}

/// The receipt a download install keeps next to its binaries, as
/// `shprd-install.json` (see [`RECEIPT_FILE`]). It is a JSON object:
///
/// ```json
/// {"installer": "shprd-release", "version": "0.1.20", "target": "aarch64-apple-darwin"}
/// ```
///
/// `installer` must be `shprd-release`; `target` is the Rust target triple of
/// the tarball that was unpacked. The install script writes it after it has
/// copied `shprd` and `shprd-tui` into the directory; self-upgrade rewrites
/// `version`. A binary with no readable receipt next to it is never replaced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    /// Always [`Receipt::INSTALLER`].
    pub installer: String,
    /// The version that was installed.
    pub version: String,
    /// The target triple of the tarball.
    pub target: String,
}

impl Receipt {
    /// The `installer` value of a release-download install.
    pub const INSTALLER: &'static str = "shprd-release";

    /// A receipt for `version` of `target`.
    pub fn new(version: &str, target: &str) -> Self {
        Self {
            installer: Self::INSTALLER.to_owned(),
            version: version.to_owned(),
            target: target.to_owned(),
        }
    }

    /// The receipt next to `exe`, when there is a valid one.
    pub fn read_beside(exe: &Path) -> Option<Self> {
        let text = fs::read_to_string(exe.parent()?.join(RECEIPT_FILE)).ok()?;
        let receipt: Self = serde_json::from_str(&text).ok()?;
        (receipt.installer == Self::INSTALLER && !receipt.target.is_empty()).then_some(receipt)
    }
}

/// Whether `exe` sits where something else owns the files: cargo's bin folder
/// or a system package path. A receipt there is not trusted.
pub fn is_package_managed(exe: &Path) -> bool {
    let parts: Vec<&str> = exe
        .components()
        .filter_map(|part| part.as_os_str().to_str())
        .collect();
    if parts.windows(2).any(|w| w == [".cargo", "bin"]) {
        return true;
    }
    // parts[0] is the root; /usr/local is where a person installs by hand.
    match (parts.get(1), parts.get(2)) {
        (Some(&"usr"), Some(&"local")) => false,
        (Some(first), _) => ["usr", "bin", "sbin", "snap", "nix", "lib"].contains(first),
        _ => false,
    }
}

/// How the binary at `exe` (symlinks resolved) was installed.
pub fn detect_install(exe: &Path) -> Install {
    if homebrew_prefix(exe).is_some() {
        Install::Homebrew
    } else if cfg!(unix) && !is_package_managed(exe) && Receipt::read_beside(exe).is_some() {
        Install::Download
    } else {
        Install::Other
    }
}

/// The release target triple for an OS and CPU (`std::env::consts` names),
/// or `None` for a combination no release is built for.
pub fn target_triple(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-gnu"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        _ => None,
    }
}

/// The tarball a release publishes for `target`: `shprd-<version>-<target>.tar.gz`.
pub fn asset_name(version: &str, target: &str) -> String {
    format!("shprd-{version}-{target}.tar.gz")
}

/// The sha256 (lowercase hex) `sums` (a `shasum` listing) gives for `asset`.
pub fn checksum_for(sums: &str, asset: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim().trim_start_matches('*');
        let name = name.strip_prefix("./").unwrap_or(name);
        (name == asset && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

/// The last check, as kept in `updates.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The version that was running when it was made: a record made by another
    /// version is stale.
    pub installed: String,
    /// When the check ended, ms since the epoch.
    pub checked_at_ms: u64,
    /// Whether it reached GitHub.
    pub ok: bool,
    /// The release it offered, when it found one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<Latest>,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// While GitHub is limiting the API: no request goes to it before this
    /// time, ms since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at_ms: Option<u64>,
    /// What the last auto-update pass did or why it did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The version an upgrade was last tried for, so a failure is not retried
    /// on every pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempted: Option<String>,
}

impl Record {
    fn path(state_dir: &Path) -> PathBuf {
        state_dir.join("updates.json")
    }

    /// The record in `state_dir`, when there is a readable one.
    pub fn read(state_dir: &Path) -> Option<Self> {
        serde_json::from_str(&fs::read_to_string(Self::path(state_dir)).ok()?).ok()
    }

    fn write(&self, state_dir: &Path) {
        let path = Self::path(state_dir);
        let tmp = path.with_extension("tmp");
        let written = serde_json::to_string_pretty(self)
            .map_err(|err| err.to_string())
            .and_then(|text| fs::write(&tmp, text).map_err(|err| err.to_string()))
            .and_then(|()| fs::rename(&tmp, &path).map_err(|err| err.to_string()));
        if let Err(why) = written {
            tracing::warn!(%why, "the update check could not be recorded");
        }
    }

    fn newer(&self) -> Option<&Latest> {
        self.latest
            .as_ref()
            .filter(|latest| self.ok && is_newer(&self.installed, &latest.version))
    }
}

/// Whether a check is due: none yet, one made by another version, or one more
/// than a day old.
///
/// While GitHub is limiting the API nothing is due before the reset time, and a
/// check that failed on the limit is due again as soon as it passes.
pub fn due(record: Option<&Record>, installed: &str, now_ms: u64) -> bool {
    let Some(record) = record else {
        return true;
    };
    if record.installed != installed {
        return true;
    }
    match record.retry_at_ms {
        Some(retry) if now_ms < retry => false,
        Some(_) if !record.ok => true,
        _ => now_ms.saturating_sub(record.checked_at_ms) >= CHECK_EVERY_MS,
    }
}

/// A release list that was had, and whether the API's limit was met on the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// The JSON text of the release list.
    pub body: String,
    /// Set when the API refused and the list came from elsewhere: no request
    /// goes to the API before this time.
    pub limited_until_ms: Option<u64>,
}

/// A release list that could not be had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// Why, in plain words.
    pub message: String,
    /// When asking again can work, when GitHub's limit is the reason.
    pub retry_at_ms: Option<u64>,
}

/// The plain-words failure for a limit that lasts until `retry_at_ms`.
pub fn rate_limited(retry_at_ms: u64) -> Failure {
    let minutes = retry_at_ms / 60_000 % (24 * 60);
    Failure {
        message: format!(
            "GitHub is limiting update checks from this network. shprd will try again around {:02}:{:02} UTC.",
            minutes / 60,
            minutes % 60
        ),
        retry_at_ms: Some(retry_at_ms),
    }
}

/// The release list a releases feed (Atom) carries, in the shape of GitHub's
/// API answer, so [`pick_latest`] reads it. The feed does not say which
/// releases are pre-releases; their tags do.
pub fn releases_from_feed(xml: &str) -> Result<String, String> {
    const MARK: &str = "/releases/tag/";
    let mut tags: Vec<serde_json::Value> = Vec::new();
    let mut rest = xml;
    while let Some(at) = rest.find(MARK) {
        let after = &rest[at + MARK.len()..];
        let end = after
            .find(|c: char| {
                matches!(c, '"' | '\'' | '<' | '&' | '?' | '#' | '/') || c.is_whitespace()
            })
            .unwrap_or(after.len());
        let tag = &after[..end];
        if !tag.is_empty() && !tags.iter().any(|seen| seen["tag_name"] == tag) {
            tags.push(serde_json::json!({ "tag_name": tag }));
        }
        rest = &after[end..];
    }
    if tags.is_empty() {
        return Err("GitHub's releases feed lists no release".to_owned());
    }
    Ok(serde_json::Value::Array(tags).to_string())
}

/// Where the releases come from: the body of GitHub's `releases` answer.
pub trait Source: Send + Sync {
    /// The JSON text of the release list, or why it could not be had.
    fn releases(&self) -> Result<String, String>;

    /// The release list as of `now_ms`, with what the API's rate limit did to
    /// it. A source that has no limit to report leaves this as it is.
    fn releases_at(&self, now_ms: u64) -> Result<Fetched, Failure> {
        let _ = now_ms;
        self.releases()
            .map(|body| Fetched {
                body,
                limited_until_ms: None,
            })
            .map_err(|message| Failure {
                message,
                retry_at_ms: None,
            })
    }
}

/// What the machine does for an upgrade.
pub trait Installer: Send + Sync {
    /// How this shprd was installed.
    fn install(&self) -> Install;
    /// Upgrades it the way it was installed, to the release `latest`.
    fn upgrade(&self, latest: &Latest) -> Result<(), String>;
    /// Why this install cannot be upgraded by shprd, for the page.
    fn cannot_reason(&self) -> &'static str {
        NOT_UPGRADABLE
    }
    /// Restarts the service so it runs the new binary. The service may be gone
    /// when this returns.
    fn restart(&self);
}

/// The updater the service holds: the installed version and the two seams.
pub struct Updates {
    installed: String,
    source: Arc<dyn Source>,
    installer: Arc<dyn Installer>,
    /// One check or pass at a time.
    busy: Mutex<()>,
}

impl std::fmt::Debug for Updates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Updates")
            .field("installed", &self.installed)
            .finish_non_exhaustive()
    }
}

impl Updates {
    /// An updater for the running `installed` version.
    pub fn new(
        installed: impl Into<String>,
        source: Arc<dyn Source>,
        installer: Arc<dyn Installer>,
    ) -> Arc<Self> {
        Arc::new(Self {
            installed: installed.into(),
            source,
            installer,
            busy: Mutex::new(()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.busy
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Asks GitHub now and records the answer, success or failure.
    pub fn check_now(&self, state_dir: &Path, now_ms: u64) -> Record {
        let _held = self.lock();
        self.check_locked(state_dir, now_ms)
    }

    fn check_locked(&self, state_dir: &Path, now_ms: u64) -> Record {
        let before = Record::read(state_dir);
        // While GitHub is limiting the API, nothing is sent before the reset.
        if let Some(held) = before
            .as_ref()
            .filter(|b| b.installed == self.installed && b.retry_at_ms.is_some_and(|t| now_ms < t))
        {
            return held.clone();
        }
        let mut retry_at_ms = None;
        let answered = Version::parse(&self.installed)
            .ok_or_else(|| {
                format!(
                    "this version, {:?}, is not one that can be compared",
                    self.installed
                )
            })
            .and_then(|installed| {
                let fetched = self.source.releases_at(now_ms).map_err(|failure| {
                    retry_at_ms = failure.retry_at_ms;
                    failure.message
                })?;
                retry_at_ms = fetched.limited_until_ms;
                pick_latest(&fetched.body, &installed)
            });
        let (ok, latest, error) = match answered {
            Ok(latest) => (true, latest, None),
            Err(why) => (false, None, Some(why)),
        };
        let same = |version: &Option<String>| {
            version
                .as_ref()
                .is_some_and(|v| latest.as_ref().is_some_and(|l| &l.version == v))
        };
        let attempted = before
            .as_ref()
            .and_then(|before| before.attempted.clone())
            .filter(|tried| same(&Some(tried.clone())));
        // A standing auto-update note survives a fresh check of the same release.
        let note = before
            .as_ref()
            .filter(|before| before.installed == self.installed)
            .and_then(|before| {
                let kept = before.latest.as_ref().map(|l| l.version.clone());
                same(&kept).then(|| before.note.clone()).flatten()
            });
        let record = Record {
            installed: self.installed.clone(),
            checked_at_ms: now_ms,
            ok,
            latest,
            error,
            retry_at_ms,
            note,
            attempted,
        };
        record.write(state_dir);
        record
    }

    /// One auto-update pass: check when a check is due, then act on what the
    /// settings say. `working` is asked only when an upgrade is otherwise due.
    pub fn pass(
        &self,
        state_dir: &Path,
        home: Option<&Path>,
        working: &dyn Fn() -> bool,
        now_ms: u64,
    ) -> Record {
        let Some(_held) = self.busy.try_lock().ok() else {
            return Record::read(state_dir).unwrap_or_else(|| self.empty(now_ms));
        };
        let mut record = Record::read(state_dir);
        if due(record.as_ref(), &self.installed, now_ms) {
            record = Some(self.check_locked(state_dir, now_ms));
        }
        let Some(mut record) = record else {
            return self.empty(now_ms);
        };
        let latest = record.newer().cloned();
        let auto = auto_on(home);
        let tried = latest
            .as_ref()
            .is_some_and(|l| record.attempted.as_deref() == Some(l.version.as_str()));
        let action = decide(
            auto,
            latest.is_some() && !tried,
            self.installer.install(),
            latest.is_some() && !tried && auto && working(),
        );
        match action {
            Action::Nothing | Action::Hint => {}
            Action::Cannot => record.note = Some(self.installer.cannot_reason().to_owned()),
            Action::Wait => record.note = Some(WAIT_WORKING.to_owned()),
            // The work check is asked again right before the upgrade starts.
            Action::Upgrade if working() => record.note = Some(WAIT_WORKING.to_owned()),
            Action::Upgrade => {
                let Some(latest) = latest else {
                    return record;
                };
                let version = latest.version.clone();
                record.attempted = Some(version.clone());
                match self.installer.upgrade(&latest) {
                    Ok(()) => {
                        record.note = Some(format!("Upgraded to shprd {version}; restarting."));
                        record.write(state_dir);
                        self.installer.restart();
                        return record;
                    }
                    Err(why) => {
                        record.note = Some(format!("Could not upgrade to shprd {version}: {why}"));
                    }
                }
            }
        }
        record.write(state_dir);
        record
    }

    fn empty(&self, now_ms: u64) -> Record {
        Record {
            installed: self.installed.clone(),
            checked_at_ms: now_ms,
            ok: false,
            latest: None,
            error: None,
            retry_at_ms: None,
            note: None,
            attempted: None,
        }
    }

    /// What the Updates page shows now.
    pub fn view(&self, state_dir: &Path, home: Option<&Path>) -> UpdatesDto {
        view(
            &self.installed,
            Record::read(state_dir).as_ref(),
            auto_on(home),
        )
    }
}

/// Whether `updates.auto` is on; off when the settings cannot be read.
pub fn auto_on(home: Option<&Path>) -> bool {
    home.and_then(|home| Loaded::read(home, None).ok())
        .is_some_and(|loaded| loaded.resolve(None).updates_auto())
}

/// The page's answer from a record: a record made by another version, or none,
/// says nothing about a release.
pub fn view(installed: &str, record: Option<&Record>, auto: bool) -> UpdatesDto {
    let record = record.filter(|record| record.installed == installed);
    let newer = record.and_then(Record::newer);
    let note = match (newer, auto) {
        (None, _) => None,
        (Some(_), false) => Some(HINT_AUTO_OFF.to_owned()),
        (Some(_), true) => record.and_then(|record| record.note.clone()),
    };
    UpdatesDto {
        installed: installed.to_owned(),
        latest: record
            .and_then(|record| record.latest.as_ref())
            .filter(|_| record.is_some_and(|record| record.ok))
            .map(|latest| latest.version.clone()),
        available: newer.is_some(),
        notes_url: newer.map(|latest| format!("{NOTES_URL_BASE}{}", latest.tag)),
        checked_at_ms: record.map(|record| record.checked_at_ms),
        check_ok: record.map(|record| record.ok),
        error: record.and_then(|record| record.error.clone()),
        auto,
        note,
    }
}

/// Whether `exe` (the running binary, symlinks resolved) is Homebrew's: it
/// lives in a `Cellar`. Answers the prefix Homebrew is installed under.
pub fn homebrew_prefix(exe: &Path) -> Option<PathBuf> {
    let mut prefix = PathBuf::new();
    for part in exe.components() {
        if part.as_os_str() == "Cellar" {
            return (!prefix.as_os_str().is_empty() && prefix != Path::new("/")).then_some(prefix);
        }
        prefix.push(part);
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).expect("a version")
    }

    #[test]
    fn versions_order_like_semver() {
        assert!(v("0.2.0") > v("0.1.9"));
        assert!(v("0.1.0") > v("0.1.0-alpha.3"));
        assert!(v("0.1.0-alpha.10") > v("0.1.0-alpha.9"));
        assert!(v("0.1.0-beta.1") > v("0.1.0-alpha.9"));
        assert_eq!(
            v("v0.1.0-alpha.2+4.gabc").cmp(&v("0.1.0-alpha.2")),
            Ordering::Equal
        );
        assert!(Version::parse("nightly").is_none());
        assert!(Version::parse("1.2").is_none());
        assert!(Version::parse("1.2.3-").is_none());
    }

    #[test]
    fn newer_same_and_older() {
        assert!(is_newer("0.1.0", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.3.0", "0.2.0"));
        assert!(!is_newer("0.1.0-alpha.2+3.gabc", "0.1.0-alpha.2"));
        assert!(is_newer("0.1.0-alpha.2", "0.1.0-alpha.3"));
        assert!(!is_newer("garbage", "0.2.0"));
    }

    const LIST: &str = r#"[
        {"tag_name":"v0.3.0-beta.1","prerelease":true,"draft":false},
        {"tag_name":"v0.9.0","prerelease":false,"draft":true},
        {"tag_name":"v0.2.0","prerelease":false,"draft":false},
        {"tag_name":"v0.1.0","prerelease":false,"draft":false},
        {"tag_name":"nightly","prerelease":false,"draft":false}
    ]"#;

    #[test]
    fn a_stable_install_is_offered_stable_releases_only() {
        let latest = pick_latest(LIST, &v("0.1.0")).unwrap().unwrap();
        assert_eq!(latest.version, "0.2.0");
        assert_eq!(latest.tag, "v0.2.0");
    }

    #[test]
    fn a_prerelease_install_is_offered_prereleases_too() {
        let latest = pick_latest(LIST, &v("0.1.0-alpha.2")).unwrap().unwrap();
        assert_eq!(latest.version, "0.3.0-beta.1");
    }

    #[test]
    fn a_list_with_nothing_to_offer_and_a_broken_one() {
        assert_eq!(pick_latest("[]", &v("0.1.0")).unwrap(), None);
        assert!(pick_latest("<html>rate limited</html>", &v("0.1.0")).is_err());
        assert!(pick_latest(r#"{"message":"API rate limit exceeded"}"#, &v("0.1.0")).is_err());
    }

    #[test]
    fn the_auto_rules() {
        use Action::*;
        use Install::*;
        assert_eq!(
            decide(false, true, Homebrew, false),
            Hint,
            "off: a hint only"
        );
        assert_eq!(decide(false, false, Homebrew, false), Nothing);
        assert_eq!(
            decide(true, false, Homebrew, false),
            Nothing,
            "no newer release"
        );
        assert_eq!(
            decide(true, true, Homebrew, true),
            Wait,
            "never while work runs"
        );
        assert_eq!(decide(true, true, Homebrew, false), Upgrade, "on and idle");
        assert_eq!(
            decide(true, true, Other, false),
            Cannot,
            "not Homebrew: notify"
        );
        assert_eq!(decide(true, true, Other, true), Cannot);
    }

    #[test]
    fn homebrew_is_a_binary_in_the_cellar() {
        assert_eq!(
            homebrew_prefix(Path::new("/opt/homebrew/Cellar/shprd/0.1.0/bin/shprd")),
            Some(PathBuf::from("/opt/homebrew"))
        );
        assert_eq!(
            homebrew_prefix(Path::new("/usr/local/Cellar/shprd/0.1.0/bin/shprd")),
            Some(PathBuf::from("/usr/local"))
        );
        assert_eq!(
            homebrew_prefix(Path::new("/Users/me/.cargo/bin/shprd")),
            None
        );
        assert_eq!(homebrew_prefix(Path::new("/Cellar/shprd")), None);
    }

    struct Fixed(Mutex<Vec<Result<String, String>>>, Mutex<u32>);

    impl Source for Fixed {
        fn releases(&self) -> Result<String, String> {
            *self.1.lock().unwrap() += 1;
            let mut answers = self.0.lock().unwrap();
            if answers.len() > 1 {
                answers.remove(0)
            } else {
                answers[0].clone()
            }
        }
    }

    struct Machine {
        install: Install,
        upgrade: Result<(), String>,
        log: Mutex<Vec<&'static str>>,
    }

    impl Installer for Machine {
        fn install(&self) -> Install {
            self.install
        }
        fn upgrade(&self, _latest: &Latest) -> Result<(), String> {
            self.log.lock().unwrap().push("upgrade");
            self.upgrade.clone()
        }
        fn restart(&self) {
            self.log.lock().unwrap().push("restart");
        }
    }

    fn rig(
        installed: &str,
        answers: Vec<Result<String, String>>,
        install: Install,
    ) -> (
        Arc<Updates>,
        Arc<Fixed>,
        Arc<Machine>,
        tempfile::TempDir,
        tempfile::TempDir,
    ) {
        let source = Arc::new(Fixed(Mutex::new(answers), Mutex::new(0)));
        let machine = Arc::new(Machine {
            install,
            upgrade: Ok(()),
            log: Mutex::new(Vec::new()),
        });
        let updates = Updates::new(installed, source.clone(), machine.clone());
        (
            updates,
            source,
            machine,
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        )
    }

    fn auto_home(on: bool) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        if on {
            let file = shprd_core::settings::user_file(home.path());
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "[updates]\nauto = true\n").unwrap();
        }
        home
    }

    #[test]
    fn a_check_runs_once_a_day_and_on_check_now() {
        let (updates, source, _m, state, _home) =
            rig("0.1.0", vec![Ok(LIST.to_owned())], Install::Homebrew);
        let idle = || false;
        let t0 = 1_000_000;
        let first = updates.pass(state.path(), None, &idle, t0);
        assert!(first.ok);
        assert_eq!(*source.1.lock().unwrap(), 1);
        updates.pass(state.path(), None, &idle, t0 + 60_000);
        updates.pass(state.path(), None, &idle, t0 + CHECK_EVERY_MS - 1);
        assert_eq!(
            *source.1.lock().unwrap(),
            1,
            "no second request inside a day"
        );
        updates.pass(state.path(), None, &idle, t0 + CHECK_EVERY_MS);
        assert_eq!(*source.1.lock().unwrap(), 2, "a day later it asks again");
        updates.check_now(state.path(), t0 + CHECK_EVERY_MS + 1);
        assert_eq!(*source.1.lock().unwrap(), 3, "Check now always asks");
        assert!(due(None, "0.1.0", 0));
        let other = Record::read(state.path()).unwrap();
        assert!(
            due(Some(&other), "0.2.0", other.checked_at_ms),
            "a new version checks again"
        );
    }

    #[test]
    fn the_view_names_a_newer_release_and_its_notes() {
        let (updates, _s, _m, state, _home) =
            rig("0.1.0", vec![Ok(LIST.to_owned())], Install::Homebrew);
        let never = updates.view(state.path(), None);
        assert_eq!(never.check_ok, None);
        assert!(!never.available);
        updates.check_now(state.path(), 5);
        let seen = updates.view(state.path(), None);
        assert!(seen.available);
        assert_eq!(seen.latest.as_deref(), Some("0.2.0"));
        assert_eq!(
            seen.notes_url.as_deref(),
            Some("https://github.com/jmvbambico/shprd/releases/tag/v0.2.0")
        );
        assert_eq!(seen.note.as_deref(), Some(HINT_AUTO_OFF));
        assert_eq!(seen.checked_at_ms, Some(5));
    }

    #[test]
    fn up_to_date_when_the_newest_is_the_installed_one() {
        let (updates, _s, _m, state, _home) =
            rig("0.2.0", vec![Ok(LIST.to_owned())], Install::Homebrew);
        updates.check_now(state.path(), 5);
        let seen = updates.view(state.path(), None);
        assert!(!seen.available);
        assert_eq!(seen.check_ok, Some(true));
        assert_eq!(seen.latest.as_deref(), Some("0.2.0"));
        assert_eq!(seen.note, None);
    }

    #[test]
    fn a_failed_check_is_a_failure_never_up_to_date() {
        let (updates, _s, _m, state, _home) = rig(
            "0.1.0",
            vec![Ok(LIST.to_owned()), Err("offline".to_owned())],
            Install::Homebrew,
        );
        updates.check_now(state.path(), 5);
        assert!(updates.view(state.path(), None).available);
        updates.check_now(state.path(), 9);
        let seen = updates.view(state.path(), None);
        assert_eq!(seen.check_ok, Some(false));
        assert_eq!(seen.error.as_deref(), Some("offline"));
        assert_eq!(seen.checked_at_ms, Some(9));
        assert!(!seen.available, "a failure claims no release either way");
        assert_eq!(seen.latest, None);
    }

    #[test]
    fn auto_off_never_upgrades() {
        let (updates, _s, machine, state, _home) =
            rig("0.1.0", vec![Ok(LIST.to_owned())], Install::Homebrew);
        let home = auto_home(false);
        let record = updates.pass(state.path(), Some(home.path()), &|| false, 1);
        assert!(machine.log.lock().unwrap().is_empty());
        let seen = updates.view(state.path(), Some(home.path()));
        assert!(seen.available && !seen.auto);
        assert_eq!(seen.note.as_deref(), Some(HINT_AUTO_OFF));
        assert_eq!(record.attempted, None);
    }

    #[test]
    fn auto_on_with_work_running_waits_and_says_so() {
        let (updates, _s, machine, state, _home) =
            rig("0.1.0", vec![Ok(LIST.to_owned())], Install::Homebrew);
        let home = auto_home(true);
        updates.pass(state.path(), Some(home.path()), &|| true, 1);
        assert!(
            machine.log.lock().unwrap().is_empty(),
            "never while a task works"
        );
        let seen = updates.view(state.path(), Some(home.path()));
        assert_eq!(seen.note.as_deref(), Some(WAIT_WORKING));
        // When the work ends the next pass upgrades.
        updates.pass(state.path(), Some(home.path()), &|| false, 2);
        assert_eq!(*machine.log.lock().unwrap(), ["upgrade", "restart"]);
    }

    #[test]
    fn auto_on_and_idle_upgrades_then_restarts_once() {
        let (updates, _s, machine, state, _home) =
            rig("0.1.0", vec![Ok(LIST.to_owned())], Install::Homebrew);
        let home = auto_home(true);
        updates.pass(state.path(), Some(home.path()), &|| false, 1);
        assert_eq!(*machine.log.lock().unwrap(), ["upgrade", "restart"]);
        updates.pass(state.path(), Some(home.path()), &|| false, 2);
        assert_eq!(
            machine.log.lock().unwrap().len(),
            2,
            "the same version is not upgraded twice"
        );
    }

    #[test]
    fn a_failed_upgrade_is_told_and_not_repeated() {
        let (updates, _s, _m, state, _home) =
            rig("0.1.0", vec![Ok(LIST.to_owned())], Install::Homebrew);
        let machine = Arc::new(Machine {
            install: Install::Homebrew,
            upgrade: Err("brew said no".to_owned()),
            log: Mutex::new(Vec::new()),
        });
        let source = Arc::new(Fixed(Mutex::new(vec![Ok(LIST.to_owned())]), Mutex::new(0)));
        let updates2 = Updates::new("0.1.0", source, machine.clone());
        drop(updates);
        let home = auto_home(true);
        updates2.pass(state.path(), Some(home.path()), &|| false, 1);
        updates2.pass(state.path(), Some(home.path()), &|| false, 2);
        assert_eq!(
            *machine.log.lock().unwrap(),
            ["upgrade"],
            "no restart, no retry"
        );
        let seen = updates2.view(state.path(), Some(home.path()));
        assert!(seen.note.unwrap().contains("brew said no"));
    }

    #[test]
    fn a_non_homebrew_install_only_notifies_and_says_why() {
        let (updates, _s, machine, state, _home) =
            rig("0.1.0", vec![Ok(LIST.to_owned())], Install::Other);
        let home = auto_home(true);
        updates.pass(state.path(), Some(home.path()), &|| false, 1);
        assert!(machine.log.lock().unwrap().is_empty());
        let seen = updates.view(state.path(), Some(home.path()));
        assert!(seen.available);
        assert_eq!(seen.note.as_deref(), Some(NOT_UPGRADABLE));
    }

    #[test]
    fn check_now_keeps_a_standing_note() {
        let (updates, _s, _m, state, _home) =
            rig("0.1.0", vec![Ok(LIST.to_owned())], Install::Other);
        let home = auto_home(true);
        updates.pass(state.path(), Some(home.path()), &|| false, 1);
        updates.check_now(state.path(), 2);
        let seen = updates.view(state.path(), Some(home.path()));
        assert_eq!(seen.note.as_deref(), Some(NOT_UPGRADABLE));
        assert_eq!(seen.checked_at_ms, Some(2));
    }

    #[test]
    fn work_that_starts_before_the_upgrade_holds_it_back() {
        let (updates, _s, machine, state, _home) =
            rig("0.1.0", vec![Ok(LIST.to_owned())], Install::Homebrew);
        let home = auto_home(true);
        let asked = std::cell::Cell::new(0);
        let busy_second_time = || {
            asked.set(asked.get() + 1);
            asked.get() > 1
        };
        updates.pass(state.path(), Some(home.path()), &busy_second_time, 1);
        assert!(machine.log.lock().unwrap().is_empty());
        let seen = updates.view(state.path(), Some(home.path()));
        assert_eq!(seen.note.as_deref(), Some(WAIT_WORKING));
    }

    /// A source whose API is limiting: `Some` bodies are what the fallback gave.
    struct Limited {
        fallback: Option<String>,
        until: u64,
        calls: Mutex<u32>,
    }

    impl Source for Limited {
        fn releases(&self) -> Result<String, String> {
            unreachable!("the limit-aware path is used")
        }
        fn releases_at(&self, _now_ms: u64) -> Result<Fetched, Failure> {
            *self.calls.lock().unwrap() += 1;
            match &self.fallback {
                Some(body) => Ok(Fetched {
                    body: body.clone(),
                    limited_until_ms: Some(self.until),
                }),
                None => Err(rate_limited(self.until)),
            }
        }
    }

    fn limited(fallback: Option<&str>) -> (Arc<Updates>, Arc<Limited>, tempfile::TempDir) {
        let source = Arc::new(Limited {
            fallback: fallback.map(str::to_owned),
            until: 10_000_000,
            calls: Mutex::new(0),
        });
        let machine = Arc::new(Machine {
            install: Install::Homebrew,
            upgrade: Ok(()),
            log: Mutex::new(Vec::new()),
        });
        (
            Updates::new("0.1.0", source.clone(), machine),
            source,
            tempfile::tempdir().unwrap(),
        )
    }

    #[test]
    fn a_limit_that_the_fallback_beats_still_finds_the_release() {
        let (updates, source, state) = limited(Some(LIST));
        let record = updates.check_now(state.path(), 1_000);
        assert!(record.ok && record.error.is_none());
        assert_eq!(record.retry_at_ms, Some(10_000_000));
        assert!(updates.view(state.path(), None).available);
        // A second press during the limit sends nothing.
        updates.check_now(state.path(), 2_000);
        assert_eq!(*source.calls.lock().unwrap(), 1);
    }

    #[test]
    fn a_limit_with_no_fallback_says_when_it_retries_and_holds_check_now() {
        let (updates, source, state) = limited(None);
        updates.check_now(state.path(), 1_000);
        let seen = updates.view(state.path(), None);
        assert_eq!(seen.check_ok, Some(false));
        let why = seen.error.unwrap();
        assert!(why.contains("try again around 02:46 UTC"), "{why}");
        assert!(!why.contains("403") && !why.contains("Forbidden"), "{why}");
        updates.check_now(state.path(), 2_000);
        updates.check_now(state.path(), 9_999_999);
        assert_eq!(*source.calls.lock().unwrap(), 1, "nothing before the reset");
        updates.check_now(state.path(), 10_000_000);
        assert_eq!(*source.calls.lock().unwrap(), 2, "asked again at the reset");
    }

    #[test]
    fn a_check_limited_by_github_is_due_again_at_the_reset_not_a_day_later() {
        let (updates, _source, state) = limited(None);
        updates.check_now(state.path(), 1_000);
        let record = Record::read(state.path());
        assert!(!due(record.as_ref(), "0.1.0", 9_999_999));
        assert!(due(record.as_ref(), "0.1.0", 10_000_000));
    }

    #[test]
    fn the_feed_becomes_a_release_list() {
        let xml = r#"<feed><link href="https://github.com/o/r/releases"/>
            <entry><link rel="alternate" href="https://github.com/o/r/releases/tag/v0.2.0"/></entry>
            <entry><link rel="alternate" href="https://github.com/o/r/releases/tag/v0.3.0-alpha.1"/></entry>
            <entry><link rel="alternate" href="https://github.com/o/r/releases/tag/v0.1.0"/></entry></feed>"#;
        let json = releases_from_feed(xml).unwrap();
        let stable = pick_latest(&json, &Version::parse("0.1.0").unwrap()).unwrap();
        assert_eq!(stable.unwrap().version, "0.2.0");
        let pre = pick_latest(&json, &Version::parse("0.2.0-alpha.1").unwrap()).unwrap();
        assert_eq!(pre.unwrap().version, "0.3.0-alpha.1");
        assert!(releases_from_feed("<feed></feed>").is_err());
    }

    #[test]
    fn the_three_kinds_of_install() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("shprd");
        fs::write(&exe, "").unwrap();
        assert_eq!(detect_install(&exe), Install::Other, "no receipt");
        fs::write(
            dir.path().join(RECEIPT_FILE),
            r#"{"installer":"shprd-release","version":"0.1.0","target":"x86_64-unknown-linux-gnu"}"#,
        )
        .unwrap();
        assert_eq!(detect_install(&exe), Install::Download);
        fs::write(dir.path().join(RECEIPT_FILE), r#"{"installer":"other"}"#).unwrap();
        assert_eq!(detect_install(&exe), Install::Other, "not ours");
        assert_eq!(
            detect_install(Path::new("/opt/homebrew/Cellar/shprd/0.1.0/bin/shprd")),
            Install::Homebrew
        );
    }

    #[test]
    fn cargo_and_system_paths_are_never_download_installs() {
        for path in [
            "/home/me/.cargo/bin/shprd",
            "/Users/me/.cargo/bin/shprd",
            "/usr/bin/shprd",
            "/usr/lib/shprd/shprd",
            "/bin/shprd",
            "/snap/shprd/1/bin/shprd",
            "/nix/store/abc-shprd/bin/shprd",
        ] {
            assert!(is_package_managed(Path::new(path)), "{path}");
        }
        for path in [
            "/usr/local/bin/shprd",
            "/home/me/.local/bin/shprd",
            "/opt/shprd/shprd",
        ] {
            assert!(!is_package_managed(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn checksums_are_found_by_asset_name() {
        let h = "ab".repeat(32);
        let sums = format!(
            "{h}  shprd-0.2.0-x.tar.gz\n{}  *shprd-0.2.0-y.tar.gz\n",
            "cd".repeat(32)
        );
        assert_eq!(checksum_for(&sums, "shprd-0.2.0-x.tar.gz"), Some(h));
        assert!(checksum_for(&sums, "shprd-0.2.0-y.tar.gz").is_some());
        assert_eq!(checksum_for(&sums, "shprd-0.2.0-z.tar.gz"), None);
        assert_eq!(
            checksum_for("short  shprd-0.2.0-x.tar.gz", "shprd-0.2.0-x.tar.gz"),
            None
        );
    }

    #[test]
    fn a_download_install_upgrades_like_homebrew() {
        use Action::*;
        assert_eq!(decide(true, true, Install::Download, true), Wait);
        assert_eq!(decide(true, true, Install::Download, false), Upgrade);
        assert_eq!(decide(false, true, Install::Download, false), Hint);
    }
}
