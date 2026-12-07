//! End-to-end tests for `shprd roster`: fake CLIs on a private `PATH` and a
//! temp copy of `data/harness`, so no real agent CLI runs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

mod support;

use support::isolate;

/// The binary under test, built by cargo for this integration test.
const BIN: &str = env!("CARGO_BIN_EXE_shprd");

/// The shipped `data/harness` directory, copied into each test's tempdir.
fn harness_source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/harness")
        .canonicalize()
        .unwrap_or_else(|_| panic!("the harness data should exist"))
}

/// A temp data directory holding a copy of `data/harness`.
fn data_dir(tmp: &TempDir) -> PathBuf {
    let source = harness_source();
    let harness = tmp.path().join("data/harness");
    if let Err(error) = fs::create_dir_all(&harness) {
        panic!("creating {} failed: {error}", harness.display());
    }
    let Ok(entries) = fs::read_dir(&source) else {
        panic!("reading {} failed", source.display());
    };
    for entry in entries.flatten() {
        let target = harness.join(entry.file_name());
        if let Err(error) = fs::copy(entry.path(), &target) {
            panic!("copying to {} failed: {error}", target.display());
        }
    }
    tmp.path().join("data")
}

/// A shell script standing in for a real agent CLI.
///
/// Written beside its final path and renamed into place, so the path the test
/// then executes is never open for writing: a sibling thread's child cannot
/// inherit a write descriptor on it and make the exec fail with `ETXTBSY`.
fn write_script(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    let temp = dir.join(format!("{name}.tmp"));
    if let Err(error) = fs::write(&temp, format!("#!/bin/sh\n{body}\n")) {
        panic!("writing {name} failed: {error}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = fs::set_permissions(&temp, fs::Permissions::from_mode(0o755)) {
            panic!("chmod {name} failed: {error}");
        }
    }
    if let Err(error) = fs::rename(&temp, &path) {
        panic!("renaming {name} into place failed: {error}");
    }
}

/// Runs `shprd roster` with `PATH` limited to `bin` and the copied data dir.
fn run(bin: &Path, data: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(BIN);
    isolate(&mut command, bin);
    match command
        .arg("roster")
        .args(args)
        .env("PATH", bin.display().to_string())
        .env("SHPRD_DATA_DIR", data.display().to_string())
        .env_remove("SHPRD_PI_MODEL")
        .output()
    {
        Ok(output) => output,
        Err(error) => panic!("running {BIN} failed: {error}"),
    }
}

#[test]
fn reports_a_fake_cli_and_the_ones_that_are_missing() {
    let tmp = match TempDir::new() {
        Ok(tmp) => tmp,
        Err(error) => panic!("tempdir failed: {error}"),
    };
    let data = data_dir(&tmp);
    let bin = tmp.path().join("bin");
    if let Err(error) = fs::create_dir_all(&bin) {
        panic!("creating {} failed: {error}", bin.display());
    }
    write_script(
        &bin,
        "claude",
        "case \"$1\" in\n  --version) echo '9.9.9 (fake)' ;;\n  auth) exit 0 ;;\nesac",
    );
    let output = run(&bin, &data, &[]);
    assert!(
        output.status.success(),
        "roster failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 5, "one line per CLI: {stdout}");
    let claude = lines
        .iter()
        .find(|line| line.starts_with("claude  "))
        .unwrap_or_else(|| panic!("no claude line in {stdout}"));
    assert!(claude.contains("9.9.9"), "version missing: {claude}");
    assert!(claude.contains("signed in"), "sign-in missing: {claude}");
    assert!(claude.ends_with("anthropic"), "vendor missing: {claude}");
    let codex = lines
        .iter()
        .find(|line| line.starts_with("codex  "))
        .unwrap_or_else(|| panic!("no codex line in {stdout}"));
    assert_eq!(
        *codex,
        "codex  not installed  -  unknown (not installed)  openai"
    );
}

#[test]
fn prints_a_json_array_when_asked() {
    let tmp = match TempDir::new() {
        Ok(tmp) => tmp,
        Err(error) => panic!("tempdir failed: {error}"),
    };
    let data = data_dir(&tmp);
    let bin = tmp.path().join("bin");
    if let Err(error) = fs::create_dir_all(&bin) {
        panic!("creating {} failed: {error}", bin.display());
    }
    write_script(
        &bin,
        "claude",
        "case \"$1\" in\n  --version) echo '9.9.9 (fake)' ;;\n  auth) echo \'{\"loggedIn\": false}\'; exit 1 ;;\nesac",
    );
    let output = run(&bin, &data, &["--json"]);
    assert!(
        output.status.success(),
        "roster --json failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let parsed: serde_json::Value = match serde_json::from_str(&stdout) {
        Ok(value) => value,
        Err(error) => panic!("output is not JSON ({error}): {stdout}"),
    };
    let rows = match parsed.as_array() {
        Some(rows) => rows,
        None => panic!("expected an array, got {parsed}"),
    };
    assert_eq!(rows.len(), 5);
    let claude = match rows.iter().find(|row| row["id"] == "claude") {
        Some(row) => row,
        None => panic!("no claude row in {parsed}"),
    };
    assert_eq!(claude["version"], "9.9.9");
    assert_eq!(claude["signin"], "signed_out");
    assert_eq!(claude["vendor"], "anthropic");
    assert_eq!(claude["reason"], serde_json::Value::Null);
}

/// An installed `shprd` finds its harness table with no data directory and no
/// checkout to read one from: the binary carries the shipped programs itself.
#[test]
fn an_installed_binary_lists_the_programs_it_ships() {
    let tmp = match TempDir::new() {
        Ok(tmp) => tmp,
        Err(error) => panic!("tempdir failed: {error}"),
    };
    // A working directory that is not a checkout, a home with no overrides and
    // an empty `PATH`: nothing on this machine can answer but the binary.
    let elsewhere = tmp.path().join("elsewhere");
    let home = tmp.path().join("home");
    let bin = tmp.path().join("bin");
    for dir in [&elsewhere, &home, &bin] {
        if let Err(error) = fs::create_dir_all(dir) {
            panic!("creating {} failed: {error}", dir.display());
        }
    }
    let mut command = Command::new(BIN);
    isolate(&mut command, &bin);
    let output = command
        .current_dir(&elsewhere)
        .args(["roster", "--json"])
        .env("PATH", &bin)
        .env_remove("SHPRD_DATA_DIR")
        .env_remove("SHPRD_PI_MODEL")
        .env("SHPRD_HOME", &home)
        .env("HOME", &home)
        .env("XDG_DATA_HOME", home.join(".local").join("share"))
        .output()
        .unwrap_or_else(|error| panic!("running {BIN} failed: {error}"));
    assert!(
        output.status.success(),
        "roster failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let rows: Vec<serde_json::Value> = match serde_json::from_str(&stdout) {
        Ok(rows) => rows,
        Err(error) => panic!("output is not JSON ({error}): {stdout}"),
    };
    let ids: Vec<&str> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
    for id in ["antigravity", "claude", "codex", "kilo", "opencode", "pi"] {
        assert!(
            ids.contains(&id),
            "{id} is missing from the roster: {ids:?}"
        );
    }
    assert_eq!(rows.len(), ids.len(), "every row names a program: {stdout}");
    assert!(
        rows.iter().all(|row| row["binary"].is_null()),
        "an empty PATH installs nothing: {stdout}"
    );
}
