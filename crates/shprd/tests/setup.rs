//! `shprd setup` against a private HOME and a fake `herdr`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn run(home: &std::path::Path, extra: &[&str]) -> (bool, String) {
    let fake = home.join("herdr");
    fs::write(
        &fake,
        format!("#!/bin/sh\necho \"$@\" >> {}/calls\n", home.display()),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_shprd"))
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("SHPRD_HOME")
        .env("HOME", home)
        .args(["setup", "--herdr-bin"])
        .arg(&fake)
        .args(extra)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into(),
    )
}

#[test]
fn setup_links_writes_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let cfg = home.join(".config/herdr/config.toml");
    fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    fs::write(&cfg, "theme = \"x\"\n").unwrap();

    let (ok, text) = run(home, &["--dry-run"]);
    assert!(ok, "{text}");
    assert_eq!(fs::read_to_string(&cfg).unwrap(), "theme = \"x\"\n");
    assert!(
        !home.join("calls").exists()
            || !fs::read_to_string(home.join("calls"))
                .unwrap()
                .contains("link")
    );

    let (ok, text) = run(home, &[]);
    assert!(ok, "{text}");
    let first = fs::read_to_string(&cfg).unwrap();
    assert!(first.starts_with("theme = \"x\"\n"));
    assert!(first.contains("# >>> shprd") && first.contains("# <<< shprd"));
    assert!(
        fs::read_to_string(home.join("calls"))
            .unwrap()
            .contains("plugin link")
    );
    assert!(
        home.join(".local/share/shprd/herdr-plugin/herdr-plugin.toml")
            .is_file()
    );

    let (ok, _) = run(home, &[]);
    assert!(ok);
    assert_eq!(fs::read_to_string(&cfg).unwrap(), first);
}
