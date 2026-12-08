//! A real Antigravity (`agy`) reviewer on a tiny packet writes a `findings.json`
//! the engine reads (SHP-299).
//!
//! `#[ignore]`: it makes a model call. A private HOME is never signed in, so the
//! run needs `SHPRD_AGY_LIVE_HOME`, a throwaway HOME the person signed `agy` in
//! to by hand (`HOME=<it> agy`); the test never touches the real one.
//!
//! ```text
//! SHPRD_AGY_LIVE_HOME=/private/tmp/agy-home \
//!   cargo test -p shprd --test agy_live -- --ignored --nocapture
//! ```

use std::process::Command;

#[test]
#[ignore = "makes a real Antigravity model call; needs SHPRD_AGY_LIVE_HOME signed in"]
fn a_real_agy_reviewer_writes_findings_the_engine_reads() {
    let Ok(home) = std::env::var("SHPRD_AGY_LIVE_HOME") else {
        panic!("set SHPRD_AGY_LIVE_HOME to a private HOME that `agy` is signed in to");
    };
    let real = std::env::var("HOME").unwrap_or_default();
    assert_ne!(home, real, "the live home must not be the real one");
    let packet = tempfile::TempDir::new().unwrap_or_else(|err| panic!("{err}"));
    std::fs::write(
        packet.path().join("contract.md"),
        "Task: greet(name) returns `Hello, <name>!`.\n\
         Diff: `-    format!(\"Hello, {name}!\")` `+    format!(\"Hello, {name}\")`\n",
    )
    .unwrap_or_else(|err| panic!("{err}"));
    // The reviewer launch of data/harness/antigravity.toml, in print mode.
    let prompt = "You are a shprd reviewer. Read contract.md in this folder, then write \
        `findings.json` here: a JSON array of {\"severity\":\"critical|major|minor|trivial\",\"title\":..,\
        \"location\":..,\"detail\":..}. Write it once, then stop.";
    let out = Command::new("agy")
        .args(["--mode", "accept-edits", "--sandbox", "-p", prompt])
        .current_dir(packet.path())
        .env("HOME", &home)
        .output()
        .unwrap_or_else(|err| panic!("agy did not start: {err}"));
    let said = String::from_utf8_lossy(&out.stdout);
    let findings = shprd_core::review::read_findings(&packet.path().join("findings.json"))
        .unwrap_or_else(|err| panic!("no readable findings.json ({err}); agy said: {said}"));
    assert!(!findings.is_empty(), "the reviewer found the dropped `!`");
}
