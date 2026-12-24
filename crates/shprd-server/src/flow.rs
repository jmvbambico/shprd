//! The repository's release flow, read from its own contributor docs.
//!
//! When a space is created the engine reads the repository's `CONTRIBUTING.md`,
//! `README.md` and agent-instructions files for the three things a release
//! needs: which branch work lands on, how a release branch syncs to it and
//! which checks gate it. What it finds is kept in `<repo>/.shprd/release-flow.json`
//! and shown on the board as a card the person confirms with one click: the
//! coordinator neither reads the docs nor sets the settings.
//!
//! [`detect`] is pure text reading and a heuristic: it reads only what a doc
//! states plainly, and a doc that states nothing yields nothing, so nothing is
//! ever invented. Confirming writes the three `tasks.release_*` keys for this
//! repository only.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shprd_core::settings::Release;

/// The docs read, in the order they win: the first to state a thing sets it.
pub const DOCS: [&str; 5] = [
    "CONTRIBUTING.md",
    "AGENTS.md",
    "CLAUDE.md",
    "README.md",
    ".github/CONTRIBUTING.md",
];

/// What the docs say about the release flow. A field the docs are silent on is
/// empty and is not offered.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Detected {
    /// The doc the first field was read from.
    #[serde(default)]
    pub source: String,
    /// The branch work lands on.
    #[serde(default)]
    pub target: Option<String>,
    /// `merge`, `rebase` or `none`.
    #[serde(default)]
    pub sync: Option<String>,
    /// The checks that gate a release.
    #[serde(default)]
    pub checks: Vec<String>,
}

impl Detected {
    /// Whether the docs said nothing at all.
    pub fn is_empty(&self) -> bool {
        self.target.is_none() && self.sync.is_none() && self.checks.is_empty()
    }

    /// What differs from the settings in force: the part left to confirm.
    pub fn against(&self, now: &Release) -> Detected {
        let sync_word = match now.sync {
            shprd_core::settings::SyncStrategy::Merge => "merge",
            shprd_core::settings::SyncStrategy::Rebase => "rebase",
            shprd_core::settings::SyncStrategy::None => "none",
        };
        Detected {
            source: self.source.clone(),
            target: self.target.clone().filter(|t| *t != now.target),
            sync: self.sync.clone().filter(|s| s != sync_word),
            checks: if self.checks.is_empty() || self.checks == now.checks {
                Vec::new()
            } else {
                self.checks.clone()
            },
        }
    }
}

/// The file in a repository that holds the detection and the person's answer.
fn file(repo: &Path) -> PathBuf {
    repo.join(".shprd").join("release-flow.json")
}

/// What is stored: the detection, and whether the person has answered.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    decided: bool,
    #[serde(flatten)]
    detected: Detected,
}

fn read(repo: &Path) -> Option<Stored> {
    serde_json::from_slice(&std::fs::read(file(repo)).ok()?).ok()
}

fn write(repo: &Path, stored: &Stored) {
    let Ok(text) = serde_json::to_string(stored) else {
        return;
    };
    let _ = std::fs::create_dir_all(repo.join(".shprd"));
    let _ = std::fs::write(file(repo), text);
}

/// Reads the docs once, when the repository's space is made, and keeps what
/// they say. Run again it changes nothing: an answer, or a detection already
/// made, stands.
pub fn detect_once(repo: &Path) {
    if file(repo).exists() {
        return;
    }
    let found = detect(repo);
    // A doc that says nothing is kept as an answered one, so the docs are not
    // read again on every start.
    write(
        repo,
        &Stored {
            decided: found.is_empty(),
            detected: found,
        },
    );
}

/// The part of the detection still waiting for the person's word, given the
/// release settings in force; `None` when there is none.
pub fn pending(repo: &Path, now: &Release) -> Option<Detected> {
    let stored = read(repo)?;
    if stored.decided {
        return None;
    }
    let left = stored.detected.against(now);
    (!left.is_empty()).then_some(left)
}

/// Records the person's answer, so the card does not come back.
pub fn settle(repo: &Path) {
    if let Some(mut stored) = read(repo) {
        stored.decided = true;
        write(repo, &stored);
    }
}

/// The detection kept for `repo`, whatever its state.
pub fn kept(repo: &Path) -> Option<Detected> {
    read(repo).map(|stored| stored.detected)
}

/// Reads the release flow out of `repo`'s docs.
pub fn detect(repo: &Path) -> Detected {
    let mut found = Detected::default();
    for name in DOCS {
        let Ok(text) = std::fs::read_to_string(repo.join(name)) else {
            continue;
        };
        let doc = read_doc(&text);
        let mut took = false;
        if found.target.is_none() && doc.target.is_some() {
            found.target = doc.target;
            took = true;
        }
        if found.sync.is_none() && doc.sync.is_some() {
            found.sync = doc.sync;
            took = true;
        }
        if found.checks.is_empty() && !doc.checks.is_empty() {
            found.checks = doc.checks;
            took = true;
        }
        if took && found.source.is_empty() {
            found.source = name.to_string();
        }
    }
    found
}

/// A backticked word in `line`, in order.
fn ticks(line: &str) -> Vec<&str> {
    line.split('`').skip(1).step_by(2).collect()
}

/// Whether `word` could be a branch or a check name: no spaces, no
/// placeholder, no path-like command.
fn plain(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= 64
        && !word.contains(|c: char| c.is_whitespace() || "<>{}()$*|;&".contains(c))
}

fn read_doc(text: &str) -> Detected {
    let mut doc = Detected::default();
    for line in text.lines() {
        let lower = line.to_lowercase();
        let words = ticks(line);
        if doc.target.is_none() {
            for lead in [
                "into",
                "against",
                "targets",
                "target branch",
                "base branch",
                "integration base",
                "release branch",
            ] {
                let Some(at) = lower.find(lead) else { continue };
                // Only a backticked word after the lead, on the same line.
                let after = line.get(at..).unwrap_or("");
                if let Some(word) = ticks(after).into_iter().find(|w| plain(w))
                    && (lower.contains("pull request")
                        || lower.contains(" pr")
                        || lower.contains("merge")
                        || lower.contains("branch"))
                {
                    doc.target = Some(word.to_string());
                    break;
                }
            }
        }
        if doc.sync.is_none() {
            let negated = ["never rebase", "don't rebase", "do not rebase", "no rebase"]
                .iter()
                .any(|n| lower.contains(n));
            if negated && lower.contains("merge") {
                doc.sync = Some("merge".into());
            } else if lower.contains("rebase")
                && !negated
                && ["onto", "before", "sync", "keep", "update"]
                    .iter()
                    .any(|w| lower.contains(w))
            {
                doc.sync = Some("rebase".into());
            } else if lower.contains("merge")
                && ["sync", "update your branch", "keep your branch"]
                    .iter()
                    .any(|w| lower.contains(w))
                && ["main", "base", "target", "upstream"]
                    .iter()
                    .any(|w| lower.contains(w))
            {
                doc.sync = Some("merge".into());
            }
        }
        if doc.checks.is_empty()
            && (lower.contains("required check")
                || lower.contains("checks must pass")
                || lower.contains("checks gate")
                || lower.contains("ci checks"))
        {
            let names: Vec<String> = words
                .iter()
                .filter(|w| plain(w))
                .map(|w| (*w).to_string())
                .collect();
            if !names.is_empty() {
                doc.checks = names;
            }
        }
    }
    doc
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use shprd_core::settings::SyncStrategy;

    fn repo_with(name: &str, text: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        dir
    }

    #[test]
    fn a_doc_that_states_the_flow_is_read() {
        let dir = repo_with(
            "CONTRIBUTING.md",
            "Open pull requests into `develop`.\n\
             Rebase onto the target before you push.\n\
             Required checks: `build`, `lint`.\n",
        );
        let found = detect(dir.path());
        assert_eq!(found.target.as_deref(), Some("develop"));
        assert_eq!(found.sync.as_deref(), Some("rebase"));
        assert_eq!(found.checks, ["build", "lint"]);
        assert_eq!(found.source, "CONTRIBUTING.md");
    }

    #[test]
    fn a_doc_that_says_nothing_yields_nothing() {
        let dir = repo_with("README.md", "# Hello\n\nRun `make` to build.\n");
        assert!(detect(dir.path()).is_empty());
    }

    #[test]
    fn a_placeholder_is_not_a_branch() {
        let dir = repo_with("AGENTS.md", "Land work into `integration/m<N>`.\n");
        assert_eq!(detect(dir.path()).target, None);
    }

    #[test]
    fn only_what_differs_from_the_settings_is_left_to_confirm() {
        let found = Detected {
            source: "x".into(),
            target: Some("main".into()),
            sync: Some("rebase".into()),
            checks: vec!["build".into()],
        };
        let now = Release {
            target: "main".into(),
            sync: SyncStrategy::Merge,
            checks: vec!["build".into()],
        };
        let left = found.against(&now);
        assert_eq!(left.target, None);
        assert_eq!(left.sync.as_deref(), Some("rebase"));
        assert!(left.checks.is_empty());
        let same = Release {
            sync: SyncStrategy::Rebase,
            ..now
        };
        assert!(found.against(&same).is_empty());
    }

    #[test]
    fn detection_is_kept_until_answered() {
        let dir = repo_with("CONTRIBUTING.md", "Open pull requests into `develop`.\n");
        let none = Release {
            target: String::new(),
            sync: SyncStrategy::Merge,
            checks: vec![],
        };
        detect_once(dir.path());
        assert_eq!(
            pending(dir.path(), &none).unwrap().target.as_deref(),
            Some("develop")
        );
        // A second detection changes nothing, and an answer stands.
        settle(dir.path());
        detect_once(dir.path());
        assert!(pending(dir.path(), &none).is_none());
    }
}
