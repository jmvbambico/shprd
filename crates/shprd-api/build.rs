//! The one build-time source of shprd's version.
//!
//! `SHPRD_VERSION` when set (CI, or a build with no `.git`), else
//! `git describe --tags --long`, else `0.0.0-dev`. It is written to `OUT_DIR`
//! and read by `shprd_api::VERSION`, which every crate uses.

#[path = "src/version_parse.rs"]
mod version_parse;

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=SHPRD_VERSION");
    println!("cargo:rerun-if-changed=build.rs");
    let env = std::env::var("SHPRD_VERSION").ok();
    let describe = if env.as_deref().is_some_and(|v| !v.trim().is_empty()) {
        None
    } else {
        watch_git();
        git(&["describe", "--tags", "--long", "--match", "v[0-9]*"])
    };
    let version = version_parse::resolve(env.as_deref(), describe.as_deref());
    let Some(out_dir) = std::env::var_os("OUT_DIR") else {
        panic!("OUT_DIR is not set: this script only runs under cargo");
    };
    let target = PathBuf::from(out_dir).join("version.txt");
    if let Err(error) = std::fs::write(&target, version) {
        panic!("writing {}: {error}", target.display());
    }
}

/// Runs git in this crate's folder; `None` when git or the repo is missing.
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Rebuild when HEAD moves or a tag is made.
fn watch_git() {
    for path in ["HEAD", "packed-refs", "refs/tags", "refs/heads"] {
        if let Some(p) = git(&["rev-parse", "--git-path", path]) {
            println!("cargo:rerun-if-changed={p}");
        }
    }
}
