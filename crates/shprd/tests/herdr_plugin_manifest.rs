//! The herdr TUI plugin manifest parses and declares what the task requires.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::path::PathBuf;

fn manifest() -> toml::Table {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../host/herdr-tui/herdr-plugin.toml");
    let text = std::fs::read_to_string(&path).expect("manifest readable");
    text.parse().expect("manifest is valid toml")
}

fn ids(m: &toml::Table, section: &str) -> Vec<String> {
    m[section]
        .as_array()
        .expect("array of tables")
        .iter()
        .map(|t| t["id"].as_str().expect("id").to_string())
        .collect()
}

#[test]
fn identity_fields_are_present() {
    let m = manifest();
    for key in ["id", "name", "version", "min_herdr_version"] {
        assert!(m[key].as_str().is_some_and(|s| !s.is_empty()), "{key}");
    }
}

#[test]
fn four_panes_and_an_action_to_open_each() {
    let m = manifest();
    let panes = ids(&m, "panes");
    assert_eq!(panes, ["tasks", "chat", "asks", "settings"]);
    for pane in m["panes"].as_array().unwrap() {
        let cmd = pane["command"].as_array().unwrap();
        assert_eq!(cmd[0].as_str(), Some("shprd"));
    }
    let actions = m["actions"].as_array().unwrap();
    for pane in &panes {
        assert!(
            actions.iter().any(|a| {
                let cmd: Vec<&str> = a["command"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect();
                cmd.windows(2).any(|w| w == ["--entrypoint", pane.as_str()])
            }),
            "no action opens {pane}"
        );
    }
}

#[test]
fn events_cover_pane_closed_and_agent_status() {
    let m = manifest();
    let on: Vec<&str> = m["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["on"].as_str().unwrap())
        .collect();
    assert_eq!(on, ["pane.closed", "pane.agent_status_changed"]);
}

#[test]
fn keys_are_not_in_the_manifest() {
    assert!(!manifest().contains_key("keys"));
}
