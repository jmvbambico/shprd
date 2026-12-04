//! The binary's side of the news: the multiplexer seam to a coordinator's pane.
//!
//! Shepherdr types its coordinator's news into the Assistant's terminal with
//! `hc send`. shprd does the same through its host adapter
//! ([`shprd_mux::Host`]) — one turn of input, never a shell string — into the
//! pane that belongs to the run's coordinator.
//!
//! Two panes can be that one, and both are found rather than guessed: the pane
//! the run recorded when it launched its own coordinator
//! (`OrchestratorLaunched`), or — in the M10 flow, where the person starts the
//! coordinator themselves — the repository space's coordinator tab, found by
//! the space's label through the host and checked against the pane `shprd
//! serve` recorded. A run with neither keeps its news for a later pass rather
//! than typing into a tab shprd cannot name.
//!
//! [`OrchestratorLaunched`]: shprd_core::event::EventKind::OrchestratorLaunched

use std::path::{Path, PathBuf};

use shprd_core::state::RunState;
use shprd_mux::{Host, PaneId};
use shprd_server::Coordinator;

/// How many stop alarms in `repo`'s news memory were later contradicted by the
/// task itself (the figure `shprd doctor` reports); zero when there is no memory.
pub fn stops_contradicted(repo: &Path) -> u32 {
    std::fs::read_to_string(shprd_server::news::memory_path(repo))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.get("stops_contradicted")?.as_u64())
        .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// The clock, in epoch milliseconds.
fn now_ms() -> u64 {
    shprd_core::log::Clock::now_ms(&shprd_core::log::SystemClock)
}

/// Why the coordinator should not be typed into, when its record ends on a
/// provider cut that waiting on this pass cannot fix: an allowance, a rate
/// limit or a sign-in cut whose reset is still ahead (or, naming none, that is
/// less than the stale window old).
pub(crate) fn held_by_limit(
    roots: &shprd_agents::transcript::Roots,
    repo: &Path,
    who: Option<&crate::cmd::spawn::FoundCoordinator>,
    now_ms: u64,
) -> Option<String> {
    use shprd_watch::records::ErrorKind;
    let (_, cut) = crate::cmd::live_fallback::coordinator_cut_in(roots, repo, who)?;
    let limited = matches!(
        cut.kind,
        ErrorKind::Quota | ErrorKind::RateLimit | ErrorKind::Auth
    );
    let holds = match cut.resets_at_ms {
        Some(at) => at > now_ms,
        // No reset named: hold only while the cut is fresh, so a recovered
        // coordinator whose last cut still stands is not shut out for good.
        None => now_ms.saturating_sub(cut.at_ms) <= shprd_watch::fallback::STALE_CUT_MS,
    };
    (limited && holds).then(|| {
        format!(
            "the coordinator is limited ({}): the line waits",
            cut.reason()
        )
    })
}

/// The mux seam the news is delivered through.
pub struct LiveNews {
    /// The host the coordinator's pane lives in.
    mux: Box<dyn Host>,
    /// The home directory the service's own pane record lives under.
    home: PathBuf,
    /// The repository whose space label names the coordinator's tab.
    repo: PathBuf,
    /// The roots the coordinator's CLI writes its record under, which say
    /// whether it is cut off at its limit (NA16).
    roots: shprd_agents::transcript::Roots,
}

impl LiveNews {
    /// A seam over the host adapter the binary drives.
    pub fn new(
        mux: Box<dyn Host>,
        home: &Path,
        repo: &Path,
        roots: shprd_agents::transcript::Roots,
    ) -> Self {
        Self {
            mux,
            home: home.to_path_buf(),
            repo: repo.to_path_buf(),
            roots,
        }
    }
}

impl Coordinator for LiveNews {
    fn pane(&self, state: &RunState) -> Option<String> {
        let repo_name = match crate::cmd::spawn::repo_name(&self.repo) {
            Ok(name) => name,
            Err(err) => {
                tracing::warn!(%err, "the coordinator's space label could not be derived");
                return None;
            }
        };
        let space = crate::cmd::spawn::repo_space_name(&repo_name);
        match crate::cmd::spawn::coordinator_pane_for(
            self.mux.as_ref(),
            &self.home,
            &self.repo,
            state,
            &space,
        ) {
            Ok(pane) => pane.map(|pane| pane.as_str().to_string()),
            Err(err) => {
                tracing::warn!(%err, "the coordinator's pane could not be found");
                None
            }
        }
    }

    fn tell(&self, pane: &str, text: &str) -> Result<(), String> {
        // A coordinator whose record ends on its limit would take a line as a
        // new turn and fail it again: the news waits (it is kept and told on a
        // later pass), and the ladder nudges or raises a card (NA16).
        let who = crate::cmd::live_fallback::running_coordinator(
            self.mux.as_ref(),
            &self.home,
            &self.repo,
        );
        if let Some(why) = held_by_limit(&self.roots, &self.repo, who.as_ref(), now_ms()) {
            return Err(why);
        }
        // Marked as shprd's own, so the agent's record does not read it as a
        // person writing (which would clear a standing provider cut).
        let text = format!("{} {text}", shprd_watch::records::SHPRD_MARK);
        self.mux
            .write(&PaneId::new(pane), &text, true)
            .map_err(|err| err.to_string())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use shprd_core::state::RunState;
    use shprd_mux::fake::FakeMux;
    use tempfile::TempDir;

    /// The pane the service recorded for the repository's space is the pane the
    /// news uses when the person started the coordinator themselves.
    #[test]
    fn a_coordinator_the_host_finds_is_the_pane_news_uses() {
        let home = TempDir::new().expect("a home");
        let repo = TempDir::new().expect("a repository");
        let mux = FakeMux::default().with_starter_tab();
        let name = crate::cmd::spawn::repo_space_name(
            &crate::cmd::spawn::repo_name(repo.path()).expect("the repository's name"),
        );
        let space = mux.create_space(&name, repo.path()).expect("the space");
        let recorded = mux
            .list_tabs(&space.id)
            .expect("the tabs")
            .first()
            .map(|tab| tab.root_pane.clone())
            .expect("the space's first tab");
        crate::cmd::spawn::record_coordinator_pane(
            home.path(),
            repo.path(),
            &space.id,
            &recorded,
            "sh",
        )
        .expect("recording the pane");

        let news = LiveNews::new(
            Box::new(mux),
            home.path(),
            repo.path(),
            shprd_agents::transcript::Roots::at(home.path()),
        );
        assert_eq!(
            news.pane(&RunState::default()).as_deref(),
            Some(recorded.as_str()),
            "the recorded tab is the coordinator's pane"
        );
    }

    /// A space with no recorded tab has nobody to tell, so the news waits.
    #[test]
    fn a_space_without_a_recorded_tab_has_no_pane() {
        let home = TempDir::new().expect("a home");
        let repo = TempDir::new().expect("a repository");
        let mux = FakeMux::default().with_starter_tab();
        let name = crate::cmd::spawn::repo_space_name(
            &crate::cmd::spawn::repo_name(repo.path()).expect("the repository's name"),
        );
        let _ = mux.create_space(&name, repo.path()).expect("the space");

        let news = LiveNews::new(
            Box::new(mux),
            home.path(),
            repo.path(),
            shprd_agents::transcript::Roots::at(home.path()),
        );
        assert_eq!(
            news.pane(&RunState::default()),
            None,
            "nothing recorded, so nothing may be typed into"
        );
    }

    #[test]
    fn the_contradicted_stop_count_is_read_from_the_memory() {
        let repo = tempfile::tempdir().expect("repo");
        assert_eq!(stops_contradicted(repo.path()), 0);
        let path = shprd_server::news::memory_path(repo.path());
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(&path, r#"{"stops_contradicted": 3}"#).expect("memory");
        assert_eq!(stops_contradicted(repo.path()), 3);
    }
}
