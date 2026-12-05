//! Repo hygiene: proof artefacts (screenshots, SHOTS/, proof/ folders) must
//! never be tracked. Lists tracked files with `git ls-files`; no network.

use std::path::Path;
use std::process::Command;

const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

/// Pure rule: is this tracked path an offender?
fn offence(path: &str) -> Option<&'static str> {
    if path.starts_with("SHOTS/") {
        return Some("file under SHOTS/");
    }
    if path.split('/').any(|seg| seg == "proof") && path.contains('/') {
        return Some("file under a proof/ folder");
    }
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    if !IMAGE_EXTS.contains(&ext.as_str()) {
        return None;
    }
    let allowed = path.starts_with("assets/")
        || path.starts_with("web/src/assets/")
        || path == "host/herdr-desktop/preview.png"
        || is_mod_icon(path);
    (!allowed).then_some("image outside the allowed folders")
}

/// `host/herdr-desktop/mods/<mod>/icons/...`
fn is_mod_icon(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("host/herdr-desktop/mods/") else {
        return false;
    };
    let mut parts = rest.split('/');
    parts.next().is_some() && parts.next() == Some("icons") && parts.next().is_some()
}

#[test]
fn rule_flags_known_offenders() {
    assert!(offence("SHOTS/a.txt").is_some());
    assert!(offence("x/proof/notes.md").is_some());
    assert!(offence("docs/shot.PNG").is_some());
    assert!(offence("assets/icon.png").is_none());
    assert!(offence("host/herdr-desktop/mods/foo/icons/a.png").is_none());
    assert!(offence("host/herdr-desktop/preview.png").is_none());
    assert!(offence("src/main.rs").is_none());
}

#[test]
fn no_tracked_proof_artefacts() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(&root)
        .output()
        .expect("run git ls-files");
    assert!(out.status.success(), "git ls-files failed");
    let listing = String::from_utf8_lossy(&out.stdout);
    let offenders: Vec<String> = listing
        .split('\0')
        .filter(|p| !p.is_empty())
        .filter_map(|p| offence(p).map(|why| format!("  {p}: {why}")))
        .collect();
    assert!(
        offenders.is_empty(),
        "tracked proof artefacts (keep them under .shprd/proof/, never commit):\n{}",
        offenders.join("\n")
    );
}
