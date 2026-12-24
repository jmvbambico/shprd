//! Approve and merge the run's integration pull request, from the board.
//!
//! The person's button, run with the person's own forge sign-in. The pull
//! request must be clean and green at the commit the person was shown. A review
//! is posted first when the forge allows one; when the signed-in account opened
//! the pull request itself the forge refuses a review (nobody approves their
//! own), and the merge goes ahead without one. If the forge then refuses that
//! plain merge (branch protection wants a review), the person's policy is to
//! merge as admin, and the outcome says it was an override. A team repository
//! and a solo one both work. The merge names the head it looked at, so a pull request that
//! moved is refused by the forge rather than merged unseen.

use shprd_core::settings::Release;
use shprd_git::forge::{Approval, Forge};

use crate::release::{self, Verdict};

/// How an approve and merge went, for the board's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// An approving review was recorded, then the pull request merged.
    ReviewedAndMerged,
    /// The forge would not take a review from the pull request's own author, so
    /// it merged without one.
    MergedWithoutReview,
    /// No review was possible and a plain merge was refused, so it merged as
    /// admin: an override of the branch's protection.
    MergedAsAdmin,
}

/// Approves (when the forge allows) and merges the pull request from `branch`
/// into `base`, which the person saw clean and green at `head`.
///
/// # Errors
///
/// A line for the person: no open pull request, not clean and green, moved
/// since it was shown, the forge refused the review or the merge.
pub fn approve_and_merge(
    forge: &dyn Forge,
    base: &str,
    branch: &str,
    head: &str,
    release: &Release,
) -> Result<Outcome, String> {
    if head.trim().is_empty() {
        return Err("the pull request has not been checked yet: wait for its checks".into());
    }
    let pr = forge
        .find_open(branch)
        .map_err(|err| format!("could not ask the forge: {err}"))?
        .ok_or_else(|| format!("there is no open pull request from {branch} into {base}"))?;
    match release::judge(forge, pr.number, release)
        .map_err(|err| format!("could not ask the forge: {err}"))?
    {
        Verdict::Ready { head: now } if now == head => {}
        Verdict::Ready { .. } => {
            return Err("the pull request changed since you looked: review it again".into());
        }
        Verdict::Conflicts => return Err("the pull request conflicts with its base".into()),
        Verdict::Pending => return Err("its checks are still running".into()),
        Verdict::Failing(names) => {
            let which = if names.is_empty() {
                String::from("a check failed")
            } else {
                format!("failing: {}", names.join(", "))
            };
            return Err(format!("its checks are not green ({which})"));
        }
    }
    let approval = forge
        .approve(pr.number)
        .map_err(|err| format!("the forge refused the approving review: {err}"))?;
    match approval {
        Approval::Approved => {
            forge
                .merge(pr.number, head)
                .map_err(|err| format!("approved, but the merge failed: {err}"))?;
            Ok(Outcome::ReviewedAndMerged)
        }
        Approval::OwnPullRequest => match forge.merge(pr.number, head) {
            Ok(()) => Ok(Outcome::MergedWithoutReview),
            Err(plain) => {
                forge.merge_admin(pr.number, head).map_err(|admin| {
                    format!("the merge failed ({plain}), and merging as admin failed: {admin}")
                })?;
                Ok(Outcome::MergedAsAdmin)
            }
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use shprd_core::settings::SyncStrategy;
    use shprd_git::forge::{FakeForge, PrStatus};

    fn release() -> Release {
        Release {
            target: String::new(),
            sync: SyncStrategy::Merge,
            checks: Vec::new(),
        }
    }

    fn forge(green: Option<bool>) -> FakeForge {
        let forge = FakeForge::new();
        let dir = tempfile::tempdir().expect("dir");
        let pr = forge
            .create("main", "integration/x", "t", &dir.path().join("b"))
            .expect("create");
        forge.set_status(
            pr.number,
            PrStatus {
                approved: false,
                checks_passed: green,
                merged: false,
                head_sha: "abc".into(),
                checks_detail: Default::default(),
            },
        );
        forge
    }

    #[test]
    fn a_green_pull_request_is_reviewed_then_merged() {
        let forge = forge(Some(true));
        let out = approve_and_merge(&forge, "main", "integration/x", "abc", &release());
        assert_eq!(out, Ok(Outcome::ReviewedAndMerged));
        let calls = forge.calls();
        let at = |what: &str| calls.iter().position(|c| c.starts_with(what));
        assert!(at("approve 1") < at("merge 1 abc"), "{calls:?}");
    }

    #[test]
    fn your_own_pull_request_skips_the_review_and_merges() {
        let forge = forge(Some(true));
        forge.set_approval(Some(Approval::OwnPullRequest));
        let out = approve_and_merge(&forge, "main", "integration/x", "abc", &release());
        assert_eq!(out, Ok(Outcome::MergedWithoutReview));
        assert!(forge.calls().iter().any(|c| c == "merge 1 abc"));
    }

    #[test]
    fn your_own_pull_request_falls_back_to_an_admin_merge_when_the_plain_merge_is_refused() {
        let forge = forge(Some(true));
        forge.set_approval(Some(Approval::OwnPullRequest));
        forge.refuse_plain_merge(false);
        let out = approve_and_merge(&forge, "main", "integration/x", "abc", &release());
        assert_eq!(out, Ok(Outcome::MergedAsAdmin));
        assert!(forge.calls().iter().any(|c| c == "merge-admin 1 abc"));
    }

    #[test]
    fn a_reviewed_pull_request_never_merges_as_admin() {
        let forge = forge(Some(true));
        forge.refuse_plain_merge(false);
        let err = approve_and_merge(&forge, "main", "integration/x", "abc", &release())
            .expect_err("refused");
        assert!(err.contains("approved, but the merge failed"), "{err}");
        assert!(!forge.calls().iter().any(|c| c.starts_with("merge-admin")));
    }

    #[test]
    fn a_refused_admin_merge_is_said() {
        let forge = forge(Some(true));
        forge.set_approval(Some(Approval::OwnPullRequest));
        forge.refuse_plain_merge(true);
        let err = approve_and_merge(&forge, "main", "integration/x", "abc", &release())
            .expect_err("refused");
        assert!(err.contains("merging as admin failed"), "{err}");
    }

    #[test]
    fn another_review_refusal_merges_nothing() {
        let forge = forge(Some(true));
        forge.set_approval(None);
        let err = approve_and_merge(&forge, "main", "integration/x", "abc", &release())
            .expect_err("refused");
        assert!(err.contains("refused the approving review"), "{err}");
        assert!(!forge.calls().iter().any(|c| c.starts_with("merge ")));
    }

    #[test]
    fn red_pending_or_moved_pull_requests_are_not_merged() {
        for (green, head, want) in [
            (Some(false), "abc", "not green"),
            (None, "abc", "still running"),
            (Some(true), "old", "changed since"),
            (Some(true), "", "not been checked"),
        ] {
            let forge = forge(green);
            let err = approve_and_merge(&forge, "main", "integration/x", head, &release())
                .expect_err("held");
            assert!(err.contains(want), "{err}");
            assert!(
                !forge
                    .calls()
                    .iter()
                    .any(|c| c.starts_with("approve ") || c.starts_with("merge "))
            );
        }
    }
}
