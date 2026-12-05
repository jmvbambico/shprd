//! Every `run:` step in `.github/workflows/*.yml` must be valid shell.
//!
//! A one-line `run:` value that contains ` #` is cut at the YAML comment, so the
//! shell gets a truncated command. Parsing each step through `bash -n` catches it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn bash_available() -> bool {
    Command::new("bash")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn collect_runs(value: &serde_yaml::Value, out: &mut Vec<String>) {
    match value {
        serde_yaml::Value::Mapping(map) => {
            for (key, val) in map {
                if let (Some("run"), Some(text)) = (key.as_str(), val.as_str()) {
                    out.push(text.to_string());
                    continue;
                }
                collect_runs(val, out);
            }
        }
        serde_yaml::Value::Sequence(seq) => seq.iter().for_each(|v| collect_runs(v, out)),
        _ => {}
    }
}

#[test]
fn every_workflow_run_step_is_valid_shell() {
    if !bash_available() {
        eprintln!("bash is missing; skipping");
        return;
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let mut checked = 0;
    let mut failures = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("read workflows dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("yml") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read workflow");
        let doc: serde_yaml::Value = serde_yaml::from_str(&text)
            .unwrap_or_else(|e| panic!("{} is not valid YAML: {e}", path.display()));
        let mut runs = Vec::new();
        collect_runs(&doc, &mut runs);
        for run in runs {
            checked += 1;
            let mut child = Command::new("bash")
                .arg("-n")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn bash");
            child
                .stdin
                .take()
                .expect("stdin")
                .write_all(run.as_bytes())
                .expect("write script");
            let out = child.wait_with_output().expect("wait bash");
            if !out.status.success() {
                failures.push(format!(
                    "{}: bash -n failed: {}\n--- step ---\n{run}",
                    path.display(),
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
    }
    assert!(checked > 0, "no run steps found");
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
