//! What the service's layout upgrade at start found, kept where the board and the
//! tick can read it.
//!
//! `shprd serve` brings the installed Herdr desktop layout up to its own version
//! when it starts (the binary does the writing: it carries the layout). The result
//! has to reach two readers in this crate: the snapshot, which tells the desktop's
//! toasts the layout was updated, and the tick, which raises a run-wide card when
//! the upgrade met a clash it may not resolve. Both read one small file in the
//! state directory, written once per start. Like [`crate::pass`], it is a mirror
//! and never a record: a decision about the layout is made from the files, not
//! from this.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The record's file name in the state directory.
const FILE: &str = "desktop-layout.json";

/// What starts every body of the run-wide card this record raises.
pub const CARD_PREFIX: &str = "shprd's layout in Herdr could not be updated by itself: ";

/// The verb that applies the update once a person has settled the clashes.
pub const APPLY_COMMAND: &str = "shprd install herdr-desktop";

/// One start's upgrade of the installed desktop layout.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutUpdate {
    /// The version the layout was brought up to, when this start did it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_to: Option<String>,
    /// What stopped the upgrade: each file the person edited that the new
    /// version also changed, and each key they rebound, one line apiece. Empty
    /// when nothing did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clashes: Vec<String>,
}

impl LayoutUpdate {
    /// Where the record lives under `state_dir`.
    pub fn path(state_dir: &Path) -> PathBuf {
        state_dir.join(FILE)
    }

    /// The record, or `None` when there is none or it cannot be read.
    pub fn read(state_dir: &Path) -> Option<Self> {
        let text = fs::read_to_string(Self::path(state_dir)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Writes the record, or removes it when it says nothing.
    pub fn write(&self, state_dir: &Path) -> io::Result<()> {
        let path = Self::path(state_dir);
        if self.updated_to.is_none() && self.clashes.is_empty() {
            return match fs::remove_file(&path) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
                _ => Ok(()),
            };
        }
        fs::create_dir_all(state_dir)?;
        let text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        fs::write(path, text)
    }

    /// The body of the run-wide card for this record's clashes, or `None` when
    /// there are none. It names each clash and the command that applies the update.
    pub fn card_body(&self) -> Option<String> {
        if self.clashes.is_empty() {
            return None;
        }
        Some(format!(
            "{CARD_PREFIX}{}. Nothing was written. Settle them, then run `{APPLY_COMMAND}`.",
            self.clashes.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn a_record_round_trips_and_an_empty_one_removes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let record = LayoutUpdate {
            updated_to: Some("9.9.9".into()),
            clashes: vec![],
        };
        record.write(dir.path()).unwrap();
        assert_eq!(LayoutUpdate::read(dir.path()), Some(record));
        LayoutUpdate::default().write(dir.path()).unwrap();
        assert_eq!(LayoutUpdate::read(dir.path()), None);
    }

    #[test]
    fn the_card_names_every_clash_and_the_command() {
        let record = LayoutUpdate {
            updated_to: None,
            clashes: vec!["layouts/shprd.json".into(), "keys.json ctrl-k".into()],
        };
        let body = record.card_body().unwrap();
        assert!(body.starts_with(CARD_PREFIX));
        assert!(body.contains("layouts/shprd.json") && body.contains("keys.json ctrl-k"));
        assert!(body.contains("shprd install herdr-desktop"));
        assert_eq!(LayoutUpdate::default().card_body(), None);
    }
}
