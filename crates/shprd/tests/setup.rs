//! `shprd setup` against a private HOME and a fake `herdr`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn run(home: &std::path::Path, extra: &[&str]) -> (bool, String) {
    run_with(home, extra, true)
}

/// Runs setup with `PATH` holding only `home` (and `shprd-tui` there when `tui`).
fn run_with(home: &std::path::Path, extra: &[&str], tui: bool) -> (bool, String) {
    if tui {
        let fake_tui = home.join("shprd-tui");
        fs::write(&fake_tui, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&fake_tui, fs::Permissions::from_mode(0o755)).unwrap();
    }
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
        .env("PATH", home)
        .args(["setup", "--herdr-bin"])
        .arg(&fake)
        .args(extra)
        .output()
        .unwrap();
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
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

#[test]
fn setup_refuses_without_shprd_tui_and_dry_run_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let (ok, text) = run_with(home, &["--dry-run"], false);
    assert!(ok, "{text}");
    assert!(
        text.contains("missing: `shprd-tui` is not on PATH"),
        "{text}"
    );
    let (ok, text) = run_with(home, &[], false);
    assert!(!ok, "{text}");
    assert!(text.contains("shprd-tui not found on PATH"), "{text}");
    assert!(!home.join(".config/herdr/config.toml").exists());
}
