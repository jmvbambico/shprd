//! Bringing a coordinator's closed tab back.
//!
//! Closing a tab in the Herdr window ends the programs in it, so a coordinator
//! whose tab was closed is not simply hidden. What keeps it alive is the Chat ·
//! Terminal switch: it parks the agent's terminal (no pane of its own), and a
//! parked terminal keeps running with its tab closed — verified live against
//! herdr-app 0.1.21. The terminal's own placement labels (`herdr.space`,
//! `herdr.tab`) are what put it back: setting them again makes the window adopt
//! the running terminal into the tab it names, the same tab id, and
//! `terminal.keep` gives a running terminal without a pane its pane again.
//!
//! Nothing here invents an id: the tab id and the space are the ones the
//! coordinator's terminal already carries, which is why a reopened tab is the
//! same tab and the chat that follows it carries on.

use shprd_mux::{MuxError, Result, TabId};

use crate::model;

use super::host::HcHost;
use crate::placement::{SPACE_LABEL, TAB_LABEL};

impl HcHost {
    /// Whether `address` shows in tab `tab` of `space`, as the window now holds
    /// the layout.
    pub(crate) fn holds_terminal(&self, space: &str, tab: &str, address: &str) -> bool {
        let _ = self.refresh_layout();
        let Ok(spaces) = self.spaces() else {
            return false;
        };
        spaces
            .into_iter()
            .find(|found| model::bare(&found.id) == model::bare(space))
            .is_some_and(|home| {
                home.tabs.iter().any(|held| {
                    model::bare(&held.id) == model::bare(tab)
                        && held
                            .terminals
                            .iter()
                            .any(|found| model::bare(found) == model::bare(address))
                })
            })
    }

    /// Puts a coordinator's running terminal back in a tab of `space`, and
    /// answers the tab id it is in.
    ///
    /// The tab is the one the terminal's own labels name when that space still
    /// exists (the same id, so the chat that followed it carries on), and
    /// [`coordinator_tab`] of `space` when the space its labels named is gone
    /// (the window dropped it with its last tab): a coordinator is never lost
    /// to a space that went away. A terminal the window kept without a pane is
    /// given one with `terminal.keep`, in a fresh tab.
    pub(crate) fn restore_coordinator(&self, space: &str, address: &str) -> Result<String> {
        let terminal = self.terminal(&shprd_mux::PaneId::new(address))?;
        if !terminal.is_live() {
            return Err(MuxError::not_found("pane", address));
        }
        let spaces = self.spaces()?;
        let known = |id: &str| {
            spaces
                .iter()
                .any(|found| model::bare(&found.id) == model::bare(id))
        };
        let own_space = terminal
            .labels
            .get(SPACE_LABEL)
            .cloned()
            .unwrap_or_default();
        let own_tab = terminal.labels.get(TAB_LABEL).cloned().unwrap_or_default();
        let (target, tab) = if !own_space.is_empty() && known(&own_space) {
            let tab = if super::host::is_coordinator_tab(&own_tab) {
                own_tab.clone()
            } else {
                super::host::coordinator_tab(&own_space)
            };
            (own_space, tab)
        } else {
            (space.to_string(), super::host::coordinator_tab(space))
        };
        if self.holds_terminal(&target, &tab, address) {
            return Ok(tab);
        }
        // The labels are set again with the tab's own values: the window adopts
        // a running terminal that carries them, and `terminal.label` is how it is
        // told to look.
        self.call_object(
            "terminal.label",
            serde_json::json!({
                "terminal": address,
                "labels": {SPACE_LABEL: target, TAB_LABEL: tab},
            }),
            "terminal",
            address,
        )?;
        if self.holds_terminal(&target, &tab, address) {
            return Ok(tab);
        }
        // The window kept the terminal without a pane (parked): a fresh pane in
        // a tab of its own is the one way left, and the tab is named what the
        // person saw before.
        let title = self.role_title(&tab);
        let made = self.window_call(
            "terminal.keep",
            &[("--terminal", address), ("--place", "tab")],
            "reopening a tab",
        )?;
        let id = made
            .get("tab")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                MuxError::command(
                    "reopening a tab",
                    format!("the window answered without a tab: {made}"),
                )
            })?
            .to_string();
        self.window_call(
            "tab.rename",
            &[("--id", &id), ("--name", &title)],
            "renaming a tab",
        )?;
        Ok(id)
    }

    /// What a tab of ours was called: the name the window gave it, or the
    /// coordinator's own when it has none.
    pub(crate) fn role_title(&self, tab: &str) -> String {
        self.tab_names_of_all()
            .unwrap_or_default()
            .into_iter()
            .find(|(id, name)| {
                model::bare(id.as_str()) == model::bare(tab) && !name.trim().is_empty()
            })
            .map(|(_, name)| name)
            .unwrap_or_else(|| "Orchestrator".to_string())
    }

    /// Every space's tabs with their ids and names.
    pub(crate) fn tab_names_of_all(&self) -> Result<Vec<(TabId, String)>> {
        let mut out = Vec::new();
        for space in self.spaces()? {
            for tab in space.tabs {
                out.push((TabId::new(tab.id), tab.name));
            }
        }
        Ok(out)
    }
}
