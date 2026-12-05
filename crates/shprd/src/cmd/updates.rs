//! The machine side of shprd's own updates: the request to GitHub, `brew
//! upgrade shprd`, and the restart that follows. The rules are
//! [`shprd_server::updates`]'s; this is only what they are allowed to do.
//!
//! The request is a plain GET of the project's public release list. It carries
//! no identity beyond a generic `User-Agent`, and `SHPRD_RELEASES_URL` (a test
//! knob) replaces the address.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use shprd_server::updates::{self, Install, Installer, Source, Updates};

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
}

impl Source for Github {
    fn releases(&self) -> Result<String, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into();
        let mut response = agent
            .get(&self.url)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "shprd-update-check")
            .call()
            .map_err(|err| format!("GitHub could not be reached: {err}"))?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("GitHub answered {status}"));
        }
        response
            .body_mut()
            .read_to_string()
            .map_err(|err| format!("GitHub's answer could not be read: {err}"))
    }
}

/// Upgrades through Homebrew when this binary is Homebrew's.
struct Brew {
    prefix: Option<PathBuf>,
    state_dir: PathBuf,
}

impl Installer for Brew {
    fn install(&self) -> Install {
        if self.prefix.is_some() {
            Install::Homebrew
        } else {
            Install::Other
        }
    }

    fn upgrade(&self) -> Result<(), String> {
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

    fn restart(&self) {
        // The window's footer starts a service that is not there; for a service
        // run without one, a detached start follows the stop. Two starts are
        // safe: the state directory's lock lets only one stay.
        let bin = self
            .prefix
            .as_ref()
            .map(|prefix| prefix.join("bin").join("shprd"));
        let me = std::process::id();
        let state_dir = self.state_dir.clone();
        std::thread::spawn(move || {
            std::thread::sleep(RESTART_DELAY);
            if let Some(bin) = bin {
                detached_start(&bin, &state_dir);
            }
            let _ = Command::new("/bin/kill")
                .args(["-TERM", "--", &me.to_string()])
                .stdin(Stdio::null())
                .status();
        });
    }
}

/// Starts `bin serve` in a shell that waits for this service to be gone first.
fn detached_start(bin: &Path, state_dir: &Path) {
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
        .arg("sleep 6; exec \"$0\" serve")
        .arg(bin)
        .current_dir(state_dir)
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
    let exe = std::env::current_exe().and_then(|path| path.canonicalize());
    let prefix = exe.ok().and_then(|exe| updates::homebrew_prefix(&exe));
    let url = std::env::var("SHPRD_RELEASES_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| updates::RELEASES_URL.to_owned());
    Updates::new(
        shprd_api::VERSION,
        Arc::new(Github { url }),
        Arc::new(Brew {
            prefix,
            state_dir: state_dir.to_path_buf(),
        }),
    )
}
