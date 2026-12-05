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
        assert_eq!(cmd[0].as_str(), Some("shprd-tui"));
        assert_eq!(cmd[1].as_str(), pane["id"].as_str());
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
fn no_event_runs_a_command_that_does_not_exist() {
    // `shprd host event` never existed; events are left out until a real
    // command handles them (the setup test checks any that are added).
    assert!(!manifest().contains_key("events"));
}

#[test]
fn keys_are_not_in_the_manifest() {
    assert!(!manifest().contains_key("keys"));
}
