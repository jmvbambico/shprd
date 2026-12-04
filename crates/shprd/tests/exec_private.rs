//! `shprd exec --private` end to end: the child sees a clean environment and a
//! live path left behind refuses the run.

#![allow(clippy::unwrap_used)]
use std::process::Command;

fn shprd() -> Command {
    Command::new(env!("CARGO_BIN_EXE_shprd"))
}

#[test]
fn child_sees_no_live_names_and_a_private_home() {
    let out = shprd()
        .args(["exec", "--private", "--", "/usr/bin/env"])
        .env("HERDR_PANE_ID", "p1")
        .env("HC_SESSION", "s")
        .env("TUIOS_X", "1")
        .env("SHPRD_HOME", "/nonexistent/live")
        .env("SHPRD_DATA_DIR", "/nonexistent/data")
        .env("XDG_STATE_HOME", "/nonexistent/state")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    for name in [
        "HERDR_",
        "HC_SESSION",
        "TUIOS_",
        "SHPRD_HOME",
        "SHPRD_DATA_DIR",
        "XDG_STATE_HOME",
    ] {
        assert!(!text.contains(name), "{name} leaked:\n{text}");
    }
    assert!(
        text.contains("HOME=/private/tmp/shprd-exec-") || !cfg!(target_os = "macos"),
        "{text}"
    );
}

#[test]
fn a_live_path_left_in_the_environment_exits_non_zero() {
    let out = shprd()
        .args(["exec", "--private", "--", "/usr/bin/true"])
        .env("HOME", "/Users/shprd-test")
        .env("LEFTOVER", "/Users/shprd-test/.config/herdr-app/x")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("refused"));
}
