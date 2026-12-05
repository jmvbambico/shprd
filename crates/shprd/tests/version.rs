//! `shprd --version` and the service's `/api/health` print the same string.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

#[test]
fn version_flag_matches_the_service_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_shprd"))
        .arg("--version")
        .output()
        .expect("shprd --version runs");
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).expect("utf-8");
    assert_eq!(text.trim(), format!("shprd {}", shprd_server::VERSION));
    assert_eq!(shprd_server::VERSION, shprd_api::VERSION);
}
