//! The machine side of shprd's own updates: the request to GitHub, `brew
//! upgrade shprd` or the release-tarball self-upgrade, and the restart that
//! follows. The rules are
//! [`shprd_server::updates`]'s; this is only what they are allowed to do.
//!
//! Auto-update works for a Homebrew install (`brew upgrade shprd`) and for a
//! release-tarball install (checksum-verified download). The tarball swap
//! keeps a backup of each live binary and renames the staged one over the live
//! path, so `shprd` and `shprd-tui` exist at their paths at every moment, even
//! if the process is killed mid-swap.
//!
//! The request is a plain GET of the project's public release list. It carries
//! no identity beyond a generic `User-Agent`, and `SHPRD_RELEASES_URL` and
//! `SHPRD_RELEASES_FEED_URL` (test knobs) replace the addresses. When the API
//! answers 403 or 429 the request falls back to the public releases feed.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use shprd_core::log::Clock;
use shprd_server::updates::{self, Failure, Fetched, Install, Installer, Source, Updates};

/// The longest the release request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// The longest `brew upgrade shprd` may run.
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// How long the service lives on after the upgrade, so its last answers
/// (the page saying "restarting") reach whoever asked.
const RESTART_DELAY: Duration = Duration::from_secs(3);

/// Reads the release list from GitHub.
struct Github {
    url: String,
    /// The releases feed on github.com, asked when the API is limiting.
    feed_url: String,
}

/// One GET, with the answer's status, headers and body read.
struct Answer {
    status: u16,
    rate_reset_secs: Option<u64>,
    retry_after_secs: Option<u64>,
    body: String,
}

impl Github {
    fn get(&self, url: &str, accept: &str) -> Result<Answer, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into();
        let mut response = agent
            .get(url)
            .header("Accept", accept)
            .header("User-Agent", "shprd-update-check")
            .call()
            .map_err(|err| format!("GitHub could not be reached: {err}"))?;
        let number = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok())
        };
        let status = response.status().as_u16();
        let rate_reset_secs = number("x-ratelimit-reset");
        let retry_after_secs = number("retry-after");
        let body = if response.status().is_success() {
            response
                .body_mut()
                .read_to_string()
                .map_err(|err| format!("GitHub's answer could not be read: {err}"))?
        } else {
            String::new()
        };
        Ok(Answer {
            status,
            rate_reset_secs,
            retry_after_secs,
            body,
        })
    }

    /// When a 403 or 429 says the limit ends: GitHub's reset header, or its
    /// `Retry-After`, or an hour from now; never in the past.
    fn limit_ends(answer: &Answer, now_ms: u64) -> u64 {
        let ends = answer
            .retry_after_secs
            .map(|secs| now_ms.saturating_add(secs.saturating_mul(1000)))
            .or_else(|| answer.rate_reset_secs.map(|secs| secs.saturating_mul(1000)))
            .unwrap_or_else(|| now_ms.saturating_add(updates::DEFAULT_LIMIT_WAIT_MS));
        ends.max(now_ms.saturating_add(60_000))
    }
}

impl Source for Github {
    fn releases(&self) -> Result<String, String> {
        let now_ms = shprd_core::log::SystemClock.now_ms();
        self.releases_at(now_ms)
            .map(|fetched| fetched.body)
            .map_err(|failure| failure.message)
    }

    fn releases_at(&self, now_ms: u64) -> Result<Fetched, Failure> {
        let plain = |message: String| Failure {
            message,
            retry_at_ms: None,
        };
        let answer = self
            .get(&self.url, "application/vnd.github+json")
            .map_err(plain)?;
        if (200..300).contains(&answer.status) {
            return Ok(Fetched {
                body: answer.body,
                limited_until_ms: None,
            });
        }
        if answer.status != 403 && answer.status != 429 {
            return Err(plain(format!("GitHub answered {}", answer.status)));
        }
        // The API's limit is met: the feed on github.com is not under it.
        let until = Self::limit_ends(&answer, now_ms);
        let feed = self
            .get(&self.feed_url, "application/atom+xml")
            .ok()
            .filter(|feed| (200..300).contains(&feed.status))
            .and_then(|feed| updates::releases_from_feed(&feed.body).ok());
        match feed {
            Some(body) => Ok(Fetched {
                body,
                limited_until_ms: Some(until),
            }),
            None => Err(updates::rate_limited(until)),
        }
    }
}

/// The biggest release tarball shprd will download.
const MAX_DOWNLOAD: u64 = 300 * 1024 * 1024;

/// The longest unpacking a tarball may take.
const UNPACK_TIMEOUT: Duration = Duration::from_secs(120);

/// How a release's files are had: the seam the tests replace.
trait Fetch: Send + Sync {
    /// The bytes at `url`, at most `limit` of them.
    fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, String>;
}

/// Downloads over HTTPS from GitHub.
struct Http;

impl Fetch for Http {
    fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(UPGRADE_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into();
        let mut response = agent
            .get(url)
            .header("User-Agent", "shprd-update-check")
            .call()
            .map_err(|err| format!("{url} could not be reached: {err}"))?;
        if !response.status().is_success() {
            return Err(format!("{url} answered {}", response.status().as_u16()));
        }
        response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|err| format!("{url} could not be downloaded: {err}"))
    }
}

/// Upgrades the way this binary was installed: through Homebrew, from a release
/// download, or not at all.
struct Local {
    kind: Install,
    /// Homebrew's prefix, when it is Homebrew's binary.
    prefix: Option<PathBuf>,
    /// The running binary (symlinks resolved), kept from before an upgrade
    /// replaces it.
    exe: PathBuf,
    state_dir: PathBuf,
    fetch: Arc<dyn Fetch>,
    /// Where releases download from, before the tag.
    download_base: String,
    os: &'static str,
    arch: &'static str,
}

impl Local {
    fn upgrade_brew(&self) -> Result<(), String> {
        let prefix = self.prefix.as_ref().ok_or("shprd is not Homebrew's")?;
        let brew = prefix.join("bin").join("brew");
        let output = shprd_core::spawn::output_timeout(
            Command::new(&brew).args(["upgrade", "shprd"]),
            UPGRADE_TIMEOUT,
        )
        .map_err(|err| format!("{} did not run: {err}", brew.display()))?;
        if output.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&output.stderr);
        let said = said.lines().rev().find(|line| !line.trim().is_empty());
        Err(format!(
            "brew upgrade shprd failed: {}",
            said.unwrap_or("no reason given")
        ))
    }

    /// Replaces `shprd` and `shprd-tui` next to the running binary with the
    /// ones in `latest`'s tarball for this OS and CPU. Any failure leaves the
    /// old files in place.
    fn upgrade_download(&self, latest: &updates::Latest) -> Result<(), String> {
        let target = updates::target_triple(self.os, self.arch)
            .ok_or_else(|| format!("no release is built for {} on {}", self.os, self.arch))?;
        let receipt = updates::Receipt::read_beside(&self.exe)
            .ok_or("the install receipt next to shprd is gone, so shprd will not replace it")?;
        let asset = updates::asset_name(&latest.version, target);
        let base = format!(
            "{}/{}",
            self.download_base.trim_end_matches('/'),
            latest.tag
        );
        let sums = self
            .fetch
            .get(&format!("{base}/{}", updates::SUMS_FILE), 1024 * 1024)?;
        let sums = String::from_utf8(sums).map_err(|_| "SHA256SUMS is not text".to_owned())?;
        let want = updates::checksum_for(&sums, &asset)
            .ok_or_else(|| format!("SHA256SUMS does not list {asset}"))?;
        let tarball = self.fetch.get(&format!("{base}/{asset}"), MAX_DOWNLOAD)?;
        let got = hex(&Sha256::digest(&tarball));
        if got != want {
            return Err(format!(
                "{asset} does not match SHA256SUMS, so it was not installed"
            ));
        }
        let dir = self.exe.parent().ok_or("shprd has no folder")?;
        let stage = dir.join(format!(".shprd-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&stage);
        fs::create_dir_all(&stage)
            .map_err(|err| format!("{} could not be made: {err}", stage.display()))?;
        let done = self.swap_in(&tarball, &stage, &asset, latest, target);
        let _ = fs::remove_dir_all(&stage);
        done?;
        let mut receipt = receipt;
        receipt.version = latest.version.clone();
        receipt.target = target.to_owned();
        if let Err(why) = write_receipt(dir, &receipt) {
            tracing::warn!(%why, "the install receipt could not be updated");
        }
        Ok(())
    }

    fn swap_in(
        &self,
        tarball: &[u8],
        stage: &Path,
        asset: &str,
        latest: &updates::Latest,
        target: &str,
    ) -> Result<(), String> {
        let pack = stage.join("pack.tar.gz");
        fs::write(&pack, tarball)
            .map_err(|err| format!("the download could not be saved: {err}"))?;
        let unpacked = stage.join("unpacked");
        fs::create_dir_all(&unpacked).map_err(|err| err.to_string())?;
        let output = shprd_core::spawn::output_timeout(
            Command::new("tar")
                .arg("-xzf")
                .arg(&pack)
                .arg("-C")
                .arg(&unpacked),
            UNPACK_TIMEOUT,
        )
        .map_err(|err| format!("tar did not run: {err}"))?;
        if !output.status.success() {
            return Err(format!("{asset} could not be unpacked"));
        }
        let root = unpacked.join(format!("shprd-{}-{target}", latest.version));
        let main_name = self.exe.file_name().ok_or("shprd has no name")?.to_owned();
        let dir = self.exe.parent().ok_or("shprd has no folder")?;
        let mut parts: Vec<(std::ffi::OsString, PathBuf)> = Vec::new();
        for (name, from) in [
            (main_name, "shprd"),
            (std::ffi::OsString::from("shprd-tui"), "shprd-tui"),
        ] {
            let src = root.join(from);
            if !src.is_file() {
                return Err(format!("{asset} holds no {from}"));
            }
            // Next to the old one, so the swap is a rename on one filesystem.
            let staged = stage.join(format!("new-{from}"));
            fs::rename(&src, &staged).map_err(|err| err.to_string())?;
            make_executable(&staged)?;
            parts.push((name, staged));
        }
        // The new shprd must run before anything is replaced.
        check_version(&parts[0].1, &latest.version)?;
        let targets: Vec<(PathBuf, PathBuf)> = parts
            .iter()
            .map(|(name, staged)| (dir.join(name), staged.clone()))
            .collect();
        // And it must still run from where it now lives.
        replace_over(
            &targets,
            |_| Ok(()),
            || check_version(&self.exe, &latest.version),
        )
    }
}

/// The backup name kept beside `dst` while it is being replaced.
fn backup_path(dst: &Path) -> PathBuf {
    let mut name = dst.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    dst.with_file_name(name)
}

/// Keeps a copy of `dst` at `backup`: a hard link (so `dst` is never touched),
/// or a copy where links are not allowed.
fn back_up(dst: &Path, backup: &Path) -> Result<(), String> {
    let _ = fs::remove_file(backup);
    if fs::hard_link(dst, backup).is_ok() {
        return Ok(());
    }
    fs::copy(dst, backup)
        .map(|_| ())
        .map_err(|err| format!("{} could not be backed up: {err}", dst.display()))
}

/// Replaces each `(live, staged)` by renaming `staged` straight over `live`,
/// so every live path exists at every moment; a backup of the old file is
/// kept beside it until all are in and `finish` agrees. `after_each` runs after
/// each rename (given how many are in). Any failure puts every backup back, by
/// renaming it over the live path, and leaves the old version in place.
fn replace_over(
    targets: &[(PathBuf, PathBuf)],
    after_each: impl Fn(usize) -> Result<(), String>,
    finish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    // (live path, its backup when it had a live file).
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let swapped = (|| {
        for (dst, staged) in targets {
            let mut backup = None;
            if dst.symlink_metadata().is_ok() {
                let old = backup_path(dst);
                back_up(dst, &old)?;
                backup = Some(old);
            }
            done.push((dst.clone(), backup));
            fs::rename(staged, dst)
                .map_err(|err| format!("{} could not be replaced: {err}", dst.display()))?;
            after_each(done.len())?;
        }
        finish()
    })();
    match swapped {
        Ok(()) => {
            for (_, backup) in done {
                if let Some(backup) = backup {
                    let _ = fs::remove_file(backup);
                }
            }
            Ok(())
        }
        Err(why) => {
            for (dst, backup) in done.into_iter().rev() {
                match backup {
                    Some(old) => {
                        let _ = fs::rename(&old, &dst);
                    }
                    None => {
                        let _ = fs::remove_file(&dst);
                    }
                }
            }
            Err(format!("{why}; the old version is still in place"))
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Runs `bin --version` and wants `shprd <version>`.
fn check_version(bin: &Path, version: &str) -> Result<(), String> {
    let output = shprd_core::spawn::output_timeout(
        Command::new(bin).arg("--version"),
        Duration::from_secs(20),
    )
    .map_err(|err| format!("the new shprd did not run: {err}"))?;
    let said = String::from_utf8_lossy(&output.stdout);
    if output.status.success() && said.trim() == format!("shprd {version}") {
        Ok(())
    } else {
        Err(format!(
            "the new shprd did not report version {version} (it said {:?})",
            said.trim()
        ))
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|err| err.to_string())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn write_receipt(dir: &Path, receipt: &updates::Receipt) -> Result<(), String> {
    let path = dir.join(updates::RECEIPT_FILE);
    let tmp = dir.join(format!("{}.tmp", updates::RECEIPT_FILE));
    let text = serde_json::to_string_pretty(receipt).map_err(|err| err.to_string())?;
    fs::write(&tmp, text)
        .and_then(|()| fs::rename(&tmp, &path))
        .map_err(|err| err.to_string())
}

impl Installer for Local {
    fn install(&self) -> Install {
        self.kind
    }

    fn cannot_reason(&self) -> &'static str {
        if cfg!(unix) {
            updates::NOT_UPGRADABLE
        } else {
            updates::NOT_ON_THIS_OS
        }
    }

    fn upgrade(&self, latest: &updates::Latest) -> Result<(), String> {
        match self.kind {
            Install::Homebrew => self.upgrade_brew(),
            Install::Download => self.upgrade_download(latest),
            Install::Other => Err("shprd cannot upgrade this install".to_owned()),
        }
    }

    fn restart(&self) {
        // The window's footer starts a service that is not there; for a service
        // run without one, a detached start follows the stop. Two starts are
        // safe: the state directory's lock lets only one stay.
        let bin = match self.kind {
            Install::Homebrew => self
                .prefix
                .as_ref()
                .map(|prefix| prefix.join("bin").join("shprd")),
            Install::Download => Some(self.exe.clone()),
            Install::Other => None,
        };
        let me = std::process::id();
        let state_dir = self.state_dir.clone();
        // The start repeats this process's own launch arguments and directory,
        // so a service run with --repo, --home or --port comes back the same.
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        let cwd = std::env::current_dir().unwrap_or_else(|_| state_dir.clone());
        std::thread::spawn(move || {
            std::thread::sleep(RESTART_DELAY);
            if let Some(bin) = bin {
                detached_start(&bin, &state_dir, &args, &cwd);
            }
            let _ = Command::new("/bin/kill")
                .args(["-TERM", "--", &me.to_string()])
                .stdin(Stdio::null())
                .status();
        });
    }
}

/// Starts `bin` with the launch `args` (in `cwd`) in a shell that waits for
/// this service to be gone first. The log lives in `state_dir`.
#[cfg(not(unix))]
fn detached_start(_bin: &Path, _state_dir: &Path, _args: &[std::ffi::OsString], _cwd: &Path) {}

#[cfg(unix)]
fn detached_start(bin: &Path, state_dir: &Path, args: &[std::ffi::OsString], cwd: &Path) {
    use std::os::unix::process::CommandExt;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state_dir.join("updates-restart.log"));
    let (out, err) = match log.and_then(|log| log.try_clone().map(|copy| (log, copy))) {
        Ok((a, b)) => (Stdio::from(a), Stdio::from(b)),
        Err(_) => (Stdio::null(), Stdio::null()),
    };
    let started = Command::new("/bin/sh")
        .arg("-c")
        .arg("sleep 6; exec \"$0\" \"$@\"")
        .arg(bin)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0)
        .spawn();
    if let Err(why) = started {
        tracing::warn!(%why, "the upgraded shprd could not be started again");
    }
}

/// The updater this service runs with: GitHub as the source, and an installer
/// that knows how this binary was installed.
pub fn updater(state_dir: &Path) -> Arc<Updates> {
    let exe = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .unwrap_or_default();
    let prefix = updates::homebrew_prefix(&exe);
    let kind = updates::detect_install(&exe);
    let download_base = std::env::var("SHPRD_RELEASE_DOWNLOAD_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| updates::DOWNLOAD_URL_BASE.to_owned());
    let url = std::env::var("SHPRD_RELEASES_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| updates::RELEASES_URL.to_owned());
    let feed_url = std::env::var("SHPRD_RELEASES_FEED_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| updates::RELEASES_FEED_URL.to_owned());
    Updates::new(
        shprd_api::VERSION,
        Arc::new(Github { url, feed_url }),
        Arc::new(Local {
            kind,
            prefix,
            exe,
            state_dir: state_dir.to_path_buf(),
            fetch: Arc::new(Http),
            download_base,
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
        }),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// Serves `status` and `body` to the first request, on a local port, and
    /// answers the address plus what the request said.
    fn serve_once(
        status: &'static str,
        body: &'static str,
    ) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let url = format!(
            "http://{}/releases",
            listener.local_addr().expect("an address")
        );
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a request");
            let mut seen = vec![0u8; 4096];
            let n = stream.read(&mut seen).expect("the request reads");
            let reply = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(reply.as_bytes())
                .expect("the reply writes");
            String::from_utf8_lossy(&seen[..n]).into_owned()
        });
        (url, handle)
    }

    #[test]
    fn the_release_list_is_read_with_a_generic_request() {
        let (url, server) = serve_once("200 OK", r#"[{"tag_name":"v0.2.0"}]"#);
        let body = Github {
            url,
            feed_url: String::new(),
        }
        .releases()
        .expect("the list");
        assert_eq!(body, r#"[{"tag_name":"v0.2.0"}]"#);
        let request = server.join().expect("the server").to_lowercase();
        assert!(request.starts_with("get /releases"), "{request}");
        assert!(
            request.contains("user-agent: shprd-update-check"),
            "{request}"
        );
        // Nothing but the request itself: no cookie, no token, no identity.
        assert!(
            !request.contains("authorization") && !request.contains("cookie"),
            "{request}"
        );
    }

    #[test]
    fn a_refusal_from_github_is_an_error_not_an_empty_list() {
        let (url, server) = serve_once("403 Forbidden", r#"{"message":"rate limit"}"#);
        let failure = Github {
            url,
            feed_url: "http://127.0.0.1:1/feed".to_owned(),
        }
        .releases_at(1_000_000)
        .expect_err("a failure");
        assert!(!failure.message.contains("403"), "{}", failure.message);
        assert!(failure.retry_at_ms.is_some());
        server.join().expect("the server");
    }

    /// Serves each reply in turn, one connection each, on one local port;
    /// answers the base address plus the requests seen.
    fn serve_seq(
        replies: Vec<(&'static str, &'static str, &'static str)>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, headers, body) in replies {
                let (mut stream, _) = listener.accept().expect("a request");
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).expect("the request reads");
                seen.push(String::from_utf8_lossy(&buf[..n]).to_lowercase());
                let reply = format!(
                    "HTTP/1.1 {status}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream
                    .write_all(reply.as_bytes())
                    .expect("the reply writes");
            }
            seen
        });
        (base, handle)
    }

    const FEED: &str = r#"<feed><entry><link rel="alternate" href="https://github.com/o/r/releases/tag/v0.2.0"/></entry><entry><link rel="alternate" href="https://github.com/o/r/releases/tag/v0.1.0"/></entry></feed>"#;
    const LIMITED: &str =
        "x-ratelimit-limit: 60\r\nx-ratelimit-remaining: 0\r\nx-ratelimit-reset: 5000\r\n";

    fn github(base: &str) -> Github {
        Github {
            url: format!("{base}/releases"),
            feed_url: format!("{base}/feed"),
        }
    }

    #[test]
    fn a_403_with_rate_limit_headers_falls_back_to_the_feed() {
        let (base, server) =
            serve_seq(vec![("403 Forbidden", LIMITED, "{}"), ("200 OK", "", FEED)]);
        let fetched = github(&base).releases_at(1_000_000).expect("the feed");
        assert_eq!(fetched.limited_until_ms, Some(5_000_000));
        assert!(fetched.body.contains("v0.2.0"), "{}", fetched.body);
        let seen = server.join().expect("the server");
        assert!(seen[1].starts_with("get /feed"), "{}", seen[1]);
        assert!(!seen[1].contains("authorization") && !seen[1].contains("cookie"));
    }

    #[test]
    fn a_429_with_retry_after_falls_back_to_the_feed() {
        let (base, server) = serve_seq(vec![
            ("429 Too Many Requests", "retry-after: 120\r\n", "{}"),
            ("200 OK", "", FEED),
        ]);
        let fetched = github(&base).releases_at(1_000_000).expect("the feed");
        assert_eq!(fetched.limited_until_ms, Some(1_120_000));
        server.join().expect("the server");
    }

    #[test]
    fn both_limited_says_when_it_will_try_again_in_plain_words() {
        let (base, server) = serve_seq(vec![
            ("403 Forbidden", LIMITED, "{}"),
            ("429 Too Many Requests", "", "{}"),
        ]);
        let failure = github(&base).releases_at(1_000_000).expect_err("a failure");
        assert_eq!(failure.retry_at_ms, Some(5_000_000));
        assert!(
            failure.message.contains("try again around 01:23 UTC"),
            "{}",
            failure.message
        );
        assert!(!failure.message.contains("403") && !failure.message.contains("Forbidden"));
        server.join().expect("the server");
    }

    #[test]
    fn nothing_listening_is_a_failure_to_reach_github() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let url = format!(
            "http://{}/releases",
            listener.local_addr().expect("an address")
        );
        drop(listener);
        let why = Github {
            url,
            feed_url: String::new(),
        }
        .releases()
        .expect_err("a failure");
        assert!(why.contains("could not be reached"), "{why}");
    }

    fn local(kind: Install, exe: PathBuf, prefix: Option<PathBuf>, fetch: Arc<dyn Fetch>) -> Local {
        Local {
            kind,
            prefix,
            exe,
            state_dir: PathBuf::from("/nowhere"),
            fetch,
            download_base: "https://example.invalid/dl".to_owned(),
            os: "linux",
            arch: "aarch64",
        }
    }

    #[test]
    fn only_a_cellar_binary_is_upgraded_through_brew() {
        let brew = local(
            Install::Homebrew,
            PathBuf::from("/opt/homebrew/Cellar/shprd/0.1.0/bin/shprd"),
            Some(PathBuf::from("/opt/homebrew")),
            Arc::new(Http),
        );
        assert_eq!(brew.install(), Install::Homebrew);
        let other = local(
            Install::Other,
            PathBuf::from("/nowhere/shprd"),
            None,
            Arc::new(Http),
        );
        assert_eq!(other.install(), Install::Other);
        assert!(
            other
                .upgrade(&updates::Latest {
                    version: "0.2.0".into(),
                    tag: "v0.2.0".into()
                })
                .is_err()
        );
    }

    /// A fake release source: URL tail -> bytes; records what was asked.
    struct FakeRelease {
        files: Vec<(String, Vec<u8>)>,
        asked: std::sync::Mutex<Vec<String>>,
    }

    impl Fetch for FakeRelease {
        fn get(&self, url: &str, _limit: u64) -> Result<Vec<u8>, String> {
            self.asked.lock().unwrap().push(url.to_owned());
            self.files
                .iter()
                .find(|(tail, _)| url.ends_with(tail.as_str()))
                .map(|(_, body)| body.clone())
                .ok_or_else(|| format!("{url} answered 404"))
        }
    }

    const NEW_OK: &str = "#!/bin/sh\necho 'shprd 0.2.0'\n";
    /// Runs fine from the staging folder, but not once it is installed.
    const NEW_BROKEN_WHEN_INSTALLED: &str = "#!/bin/sh\ncase \"$0\" in */.shprd-update-*) echo 'shprd 0.2.0';; *) echo oops; exit 1;; esac\n";

    /// A tarball shaped like pack-release.sh's, holding `shprd_script`.
    fn tarball(dir: &Path, version: &str, target: &str, shprd_script: &str) -> Vec<u8> {
        let name = format!("shprd-{version}-{target}");
        let root = dir.join(&name);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("shprd"), shprd_script).unwrap();
        fs::write(root.join("shprd-tui"), "#!/bin/sh\necho new tui\n").unwrap();
        let out = dir.join("t.tar.gz");
        let status = Command::new("tar")
            .arg("-C")
            .arg(dir)
            .arg("-czf")
            .arg(&out)
            .arg(&name)
            .status()
            .unwrap();
        assert!(status.success());
        fs::read(out).unwrap()
    }

    struct Rig {
        _home: tempfile::TempDir,
        bin: PathBuf,
        release: Arc<FakeRelease>,
        local: Local,
    }

    fn rig(os: &'static str, arch: &'static str, script: &str, sums_hash: Option<&str>) -> Rig {
        let home = tempfile::tempdir().unwrap();
        let bin_dir = home.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join("shprd");
        fs::write(&bin, "old shprd").unwrap();
        fs::write(bin_dir.join("shprd-tui"), "old tui").unwrap();
        let triple = updates::target_triple(os, arch).unwrap();
        fs::write(
            bin_dir.join(updates::RECEIPT_FILE),
            serde_json::to_string(&updates::Receipt::new("0.1.0", triple)).unwrap(),
        )
        .unwrap();
        let pack_dir = home.path().join("pack");
        fs::create_dir_all(&pack_dir).unwrap();
        let tar = tarball(&pack_dir, "0.2.0", triple, script);
        let asset = updates::asset_name("0.2.0", triple);
        let hash = sums_hash.map_or_else(|| hex(&Sha256::digest(&tar)), str::to_owned);
        // The other platforms' tarballs are listed too, with other contents.
        let sums = format!(
            "{}  shprd-0.2.0-other.tar.gz\n{hash}  {asset}\n",
            "0".repeat(64)
        );
        let release = Arc::new(FakeRelease {
            files: vec![
                (format!("/v0.2.0/{asset}"), tar),
                ("/v0.2.0/SHA256SUMS".to_owned(), sums.into_bytes()),
            ],
            asked: std::sync::Mutex::new(Vec::new()),
        });
        let mut local = local(Install::Download, bin.clone(), None, release.clone());
        local.os = os;
        local.arch = arch;
        Rig {
            _home: home,
            bin,
            release,
            local,
        }
    }

    fn latest() -> updates::Latest {
        updates::Latest {
            version: "0.2.0".into(),
            tag: "v0.2.0".into(),
        }
    }

    fn leftovers(bin: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(bin.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    #[test]
    fn each_os_and_cpu_gets_its_own_asset() {
        for (os, arch, want) in [
            (
                "macos",
                "aarch64",
                "shprd-0.2.0-aarch64-apple-darwin.tar.gz",
            ),
            ("macos", "x86_64", "shprd-0.2.0-x86_64-apple-darwin.tar.gz"),
            (
                "linux",
                "aarch64",
                "shprd-0.2.0-aarch64-unknown-linux-gnu.tar.gz",
            ),
            (
                "linux",
                "x86_64",
                "shprd-0.2.0-x86_64-unknown-linux-gnu.tar.gz",
            ),
        ] {
            let rig = rig(os, arch, NEW_OK, None);
            rig.local
                .upgrade(&latest())
                .unwrap_or_else(|e| panic!("{os} {arch}: {e}"));
            let asked = rig.release.asked.lock().unwrap().clone();
            assert!(
                asked
                    .iter()
                    .any(|u| u.ends_with(&format!("/v0.2.0/{want}"))),
                "{asked:?}"
            );
            assert!(asked.iter().any(|u| u.ends_with("/v0.2.0/SHA256SUMS")));
        }
        assert_eq!(updates::target_triple("windows", "x86_64"), None);
        assert_eq!(updates::target_triple("linux", "riscv64"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_download_install_is_replaced_in_place_and_keeps_no_leftovers() {
        let rig = rig("linux", "x86_64", NEW_OK, None);
        rig.local.upgrade(&latest()).unwrap();
        assert_eq!(fs::read_to_string(&rig.bin).unwrap(), NEW_OK);
        let tui = fs::read_to_string(rig.bin.with_file_name("shprd-tui")).unwrap();
        assert!(tui.contains("new tui"));
        assert_eq!(
            leftovers(&rig.bin),
            ["shprd", "shprd-install.json", "shprd-tui"]
        );
        let receipt = updates::Receipt::read_beside(&rig.bin).unwrap();
        assert_eq!(receipt.version, "0.2.0");
    }

    #[cfg(unix)]
    #[test]
    fn a_checksum_mismatch_is_refused_and_nothing_changes() {
        let rig = rig("linux", "x86_64", NEW_OK, Some(&"a".repeat(64)));
        let why = rig.local.upgrade(&latest()).unwrap_err();
        assert!(why.contains("does not match SHA256SUMS"), "{why}");
        assert_eq!(fs::read_to_string(&rig.bin).unwrap(), "old shprd");
        assert_eq!(
            leftovers(&rig.bin),
            ["shprd", "shprd-install.json", "shprd-tui"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_asset_missing_from_the_sums_is_refused() {
        let mut rig = rig("linux", "x86_64", NEW_OK, None);
        rig.local.arch = "aarch64"; // the sums list only the x86_64 tarball
        let why = rig.local.upgrade(&latest()).unwrap_err();
        assert!(why.contains("SHA256SUMS does not list"), "{why}");
        assert_eq!(fs::read_to_string(&rig.bin).unwrap(), "old shprd");
    }

    #[cfg(unix)]
    #[test]
    fn a_new_binary_that_will_not_run_never_replaces_the_old() {
        let rig = rig("linux", "x86_64", "#!/bin/sh\necho 'shprd 9.9.9'\n", None);
        let why = rig.local.upgrade(&latest()).unwrap_err();
        assert!(why.contains("did not report version 0.2.0"), "{why}");
        assert_eq!(fs::read_to_string(&rig.bin).unwrap(), "old shprd");
        assert_eq!(
            leftovers(&rig.bin),
            ["shprd", "shprd-install.json", "shprd-tui"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_swap_rolls_back_to_the_old_binaries() {
        let rig = rig("linux", "x86_64", NEW_BROKEN_WHEN_INSTALLED, None);
        let why = rig.local.upgrade(&latest()).unwrap_err();
        assert!(why.contains("old version is still in place"), "{why}");
        assert_eq!(fs::read_to_string(&rig.bin).unwrap(), "old shprd");
        let tui = fs::read_to_string(rig.bin.with_file_name("shprd-tui")).unwrap();
        assert_eq!(tui, "old tui");
        assert_eq!(
            leftovers(&rig.bin),
            ["shprd", "shprd-install.json", "shprd-tui"]
        );
        assert_eq!(
            updates::Receipt::read_beside(&rig.bin).unwrap().version,
            "0.1.0"
        );
    }

    /// Runs `replace_over` on two fake binaries, failing after `fail_after`
    /// of them are in; the live paths must exist at every step.
    #[cfg(unix)]
    fn swap_failing_after(fail_after: usize) {
        let dir = tempfile::tempdir().unwrap();
        let mut targets = Vec::new();
        for name in ["shprd", "shprd-tui"] {
            let live = dir.path().join(name);
            let staged = dir.path().join(format!("new-{name}"));
            fs::write(&live, format!("old {name}")).unwrap();
            fs::write(&staged, format!("new {name}")).unwrap();
            targets.push((live, staged));
        }
        let live: Vec<PathBuf> = targets.iter().map(|(l, _)| l.clone()).collect();
        let why = replace_over(
            &targets,
            |n| {
                assert!(live.iter().all(|p| p.is_file()), "a live path vanished");
                if n == fail_after {
                    Err("killed".to_owned())
                } else {
                    Ok(())
                }
            },
            || Ok(()),
        )
        .unwrap_err();
        assert!(why.contains("old version is still in place"), "{why}");
        assert_eq!(fs::read_to_string(&live[0]).unwrap(), "old shprd");
        assert_eq!(fs::read_to_string(&live[1]).unwrap(), "old shprd-tui");
        assert!(!dir.path().join("shprd.old").exists());
        assert!(!dir.path().join("shprd-tui.old").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_after_the_first_binary_restores_both() {
        swap_failing_after(1);
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_after_the_second_binary_restores_both() {
        swap_failing_after(2);
    }

    #[cfg(unix)]
    #[test]
    fn the_swap_keeps_a_backup_until_it_is_done() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("shprd");
        let staged = dir.path().join("new");
        fs::write(&live, "old").unwrap();
        fs::write(&staged, "new").unwrap();
        replace_over(
            &[(live.clone(), staged)],
            |_| {
                assert_eq!(
                    fs::read_to_string(dir.path().join("shprd.old")).unwrap(),
                    "old"
                );
                assert_eq!(fs::read_to_string(&live).unwrap(), "new");
                Ok(())
            },
            || Ok(()),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&live).unwrap(), "new");
        assert!(!dir.path().join("shprd.old").exists());
    }

    #[cfg(unix)]
    #[test]
    fn without_its_receipt_a_binary_is_not_replaced() {
        let rig = rig("linux", "x86_64", NEW_OK, None);
        fs::remove_file(rig.bin.with_file_name(updates::RECEIPT_FILE)).unwrap();
        assert_eq!(updates::detect_install(&rig.bin), Install::Other);
        assert!(rig.local.upgrade(&latest()).is_err());
        assert_eq!(fs::read_to_string(&rig.bin).unwrap(), "old shprd");
    }
}
