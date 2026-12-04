//! The release pull request's gate: when it reaches "needs you".
//!
//! The release (integration) pull request is the person's to look at only when
//! it merges cleanly into its target and its checks pass. [`judge`] is that
//! rule, read from what the forge says; the board uses it to decide whether to
//! draw the card, and the tick uses it to decide what to do about a pull
//! request that does not qualify:
//!
//! - conflicts: no card, and a sync of the target into the release branch
//!   through the reviewed path (`shprd_git::sync::sync_base`) when the strategy
//!   is `merge`; otherwise, or when the sync conflicts, news to the coordinator;
//! - failing checks: no card, and news to the coordinator naming the failing
//!   jobs (never an escalation card);
//! - clean and green: the card, carrying the head it was checked at.
//!
//! Nothing here forces a push or writes a target branch.

use std::path::Path;

use shprd_core::settings::{Loaded, Release, SyncStrategy};
use shprd_git::forge::{Forge, ForgeError};

/// What the forge says about the release pull request, as the gate reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Clean and green at `head`: the card shows.
    Ready {
        /// The head commit the verdict was reached at.
        head: String,
    },
    /// The forge says it conflicts with its target.
    Conflicts,
    /// Checks failed; these are the failing jobs (maybe none named).
    Failing(Vec<String>),
    /// Checks have not reported yet.
    Pending,
}

/// Judges pull request `number` against the release settings.
///
/// A configured `release.checks` list narrows which failures count: a failure
/// of a check that list does not name is not the gate's business.
///
/// # Errors
///
/// Fails when the forge cannot be asked.
pub fn judge(forge: &dyn Forge, number: u64, release: &Release) -> Result<Verdict, ForgeError> {
    if forge.mergeable(number)? == Some(false) {
        return Ok(Verdict::Conflicts);
    }
    let status = forge.status(number)?;
    match status.checks_passed {
        None => return Ok(Verdict::Pending),
        Some(false) => {
            let failing = forge.failing_checks(number)?;
            let had_names = !failing.is_empty();
            let counted: Vec<String> = if release.checks.is_empty() {
                failing
            } else {
                failing
                    .into_iter()
                    .filter(|name| release.checks.iter().any(|want| want == name))
                    .collect()
            };
            // A red status with no job named stays held; only a named failure
            // outside the configured list is ignored.
            if release.checks.is_empty() || !counted.is_empty() || !had_names {
                return Ok(Verdict::Failing(counted));
            }
        }
        Some(true) => {}
    }
    Ok(Verdict::Ready {
        head: status.head_sha,
    })
}

/// The release settings for a repository; the built-in ones when the settings
/// cannot be read.
pub fn settings(home: Option<&Path>, repo: &Path) -> Release {
    let fallback = Release {
        target: String::new(),
        sync: SyncStrategy::Merge,
        checks: Vec::new(),
    };
    let Some(home) = home else {
        return fallback;
    };
    match Loaded::read(home, Some(repo)) {
        Ok(loaded) => loaded.resolve(None).tasks().release,
        Err(_) => fallback,
    }
}

/// The coordinator line for a verdict that holds the card back, with a key that
/// changes when the head or the failing jobs do, so it is told once per state.
pub fn news(
    verdict: &Verdict,
    branch: &str,
    target: &str,
    strategy: SyncStrategy,
) -> Option<(String, String)> {
    match verdict {
        Verdict::Conflicts => {
            let how = match strategy {
                SyncStrategy::Merge => "a sync of the target into it conflicted",
                SyncStrategy::Rebase => {
                    "the strategy is rebase, which shprd never force-pushes: rebase it by hand or hand it to a task"
                }
                SyncStrategy::None => "sync is off: hand it to a task or sync it by hand",
            };
            Some((
                format!("conflicts:{branch}:{target}:{strategy:?}"),
                format!("the release pull request {branch} conflicts with {target}; {how}"),
            ))
        }
        Verdict::Failing(names) => {
            let jobs = if names.is_empty() {
                "its checks".to_string()
            } else {
                names.join(", ")
            };
            Some((
                format!("failing:{branch}:{jobs}"),
                format!("the release pull request {branch} has failing checks: {jobs}"),
            ))
        }
        Verdict::Ready { .. } | Verdict::Pending => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use shprd_git::forge::{Pr, PrStatus};
    use std::path::Path;

    struct Fake {
        mergeable: Option<bool>,
        checks: Option<bool>,
        failing: Vec<String>,
    }

    impl Forge for Fake {
        fn find_open(&self, _: &str) -> Result<Option<Pr>, ForgeError> {
            Ok(None)
        }
        fn create(&self, _: &str, _: &str, _: &str, _: &Path) -> Result<Pr, ForgeError> {
            unreachable!()
        }
        fn edit_body(&self, _: u64, _: &Path) -> Result<(), ForgeError> {
            Ok(())
        }
        fn status(&self, _: u64) -> Result<PrStatus, ForgeError> {
            Ok(PrStatus {
                approved: false,
                checks_passed: self.checks,
                merged: false,
                head_sha: "abc123".into(),
                checks_detail: Default::default(),
            })
        }
        fn merge(&self, _: u64, _: &str) -> Result<(), ForgeError> {
            Ok(())
        }
        fn mergeable(&self, _: u64) -> Result<Option<bool>, ForgeError> {
            Ok(self.mergeable)
        }
        fn failing_checks(&self, _: u64) -> Result<Vec<String>, ForgeError> {
            Ok(self.failing.clone())
        }
    }

    fn release(checks: &[&str]) -> Release {
        Release {
            target: String::new(),
            sync: SyncStrategy::Merge,
            checks: checks.iter().map(|c| c.to_string()).collect(),
        }
    }

    fn fake(mergeable: Option<bool>, checks: Option<bool>, failing: &[&str]) -> Fake {
        Fake {
            mergeable,
            checks,
            failing: failing.iter().map(|c| c.to_string()).collect(),
        }
    }

    #[test]
    fn clean_and_green_is_ready_at_its_head() {
        let got = judge(&fake(Some(true), Some(true), &[]), 1, &release(&[]));
        assert_eq!(
            got.unwrap(),
            Verdict::Ready {
                head: "abc123".into()
            }
        );
    }

    #[test]
    fn conflicts_hold_the_card_back() {
        let got = judge(&fake(Some(false), Some(true), &[]), 1, &release(&[]));
        assert_eq!(got.unwrap(), Verdict::Conflicts);
    }

    #[test]
    fn failing_checks_name_the_failing_jobs() {
        let got = judge(
            &fake(Some(true), Some(false), &["lint", "web"]),
            1,
            &release(&[]),
        );
        assert_eq!(
            got.unwrap(),
            Verdict::Failing(vec!["lint".into(), "web".into()])
        );
    }

    #[test]
    fn running_checks_are_not_green() {
        let got = judge(&fake(Some(true), None, &[]), 1, &release(&[]));
        assert_eq!(got.unwrap(), Verdict::Pending);
    }

    #[test]
    fn a_failure_outside_the_configured_checks_is_ignored() {
        let got = judge(&fake(None, Some(false), &["docs"]), 1, &release(&["lint"]));
        assert_eq!(
            got.unwrap(),
            Verdict::Ready {
                head: "abc123".into()
            }
        );
        let got = judge(
            &fake(None, Some(false), &["docs", "lint"]),
            1,
            &release(&["lint"]),
        );
        assert_eq!(got.unwrap(), Verdict::Failing(vec!["lint".into()]));
        let got = judge(&fake(None, Some(false), &[]), 1, &release(&["lint"]));
        assert_eq!(got.unwrap(), Verdict::Failing(vec![]), "red with no names");
    }

    #[test]
    fn news_depends_on_the_strategy_and_never_on_green() {
        let v = Verdict::Conflicts;
        for s in [
            SyncStrategy::Merge,
            SyncStrategy::Rebase,
            SyncStrategy::None,
        ] {
            assert!(news(&v, "int", "main", s).is_some());
        }
        let line = news(
            &Verdict::Failing(vec!["lint".into()]),
            "int",
            "main",
            SyncStrategy::Merge,
        );
        assert!(line.unwrap().1.contains("lint"));
        assert!(
            news(
                &Verdict::Ready { head: "x".into() },
                "int",
                "main",
                SyncStrategy::Merge
            )
            .is_none()
        );
    }
}
