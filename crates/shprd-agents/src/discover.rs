//! Model discovery from an installed program's own executable.
//!
//! Claude Code has no model-list command, but its binary carries every model id
//! `--model` takes: the aliases (`opus`, `sonnet`, `fable`, `haiku`), their
//! `[1m]` forms and the full names (`claude-opus-5-6`). [`scan_ids`] reads those
//! out of any byte stream; [`discover_ids`] runs it on the binary and keeps the
//! answer per Claude Code version in a small cache file, so the (large) binary
//! is read again only after an update.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::detect;
use crate::spec::HarnessSpec;

/// The aliases Claude Code takes, in the order the picker lists them.
const ALIASES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];

/// The oldest model generation offered. The binary also carries retired names
/// (`claude-opus-4-0`, dated snapshots) that no picker should show.
const MIN_GENERATION: u32 = 5;

/// How long `--version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// The cache file's name under [`cache_dir`].
const CACHE_FILE: &str = "claude-models.json";

/// The model ids found in `reader`: aliases first (each followed by its `[1m]`
/// form when the binary has one), then full names, newest first.
///
/// A token counts only when it is a whole run of `[a-z0-9.\-\[\]]` bytes, so
/// `opus` inside a longer word is not an alias. The reader is consumed in
/// chunks; nothing larger than one chunk is held.
pub fn scan_ids(mut reader: impl Read) -> io::Result<Vec<String>> {
    let mut found = std::collections::BTreeSet::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut token: Vec<u8> = Vec::new();
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for &byte in &buf[..n] {
            if is_token_byte(byte) {
                // A token longer than any model id is not one; stop growing it.
                if token.len() <= 48 {
                    token.push(byte);
                }
            } else {
                take(&mut token, &mut found);
            }
        }
    }
    take(&mut token, &mut found);
    Ok(order(found))
}

/// Whether `byte` can be part of a model id.
fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.' | b'[' | b']')
}

/// Keep the finished `token` when it is a model id.
fn take(token: &mut Vec<u8>, found: &mut std::collections::BTreeSet<String>) {
    if !token.is_empty()
        && token.len() <= 48
        && let Ok(text) = std::str::from_utf8(token)
        && model_key(text).is_some()
    {
        found.insert(text.to_owned());
    }
    token.clear();
}

/// For a model id: `(family index, generation, minor)`, or `None` when the text
/// is not one. An alias has generation `u32::MAX`, so it sorts before names.
fn model_key(id: &str) -> Option<(usize, u32, u32)> {
    let base = id.strip_suffix("[1m]").unwrap_or(id);
    if let Some(index) = ALIASES.iter().position(|alias| *alias == base) {
        return Some((index, u32::MAX, 0));
    }
    let rest = base.strip_prefix("claude-")?;
    let (family, version) = rest.split_once('-')?;
    let index = ALIASES.iter().position(|alias| *alias == family)?;
    let mut parts = version.split('-');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = match parts.next() {
        Some(part) if part.len() <= 2 => part.parse().ok()?,
        Some(_) => return None, // a dated snapshot such as `-20250514`
        None => 0,
    };
    if parts.next().is_some() || major < MIN_GENERATION {
        return None;
    }
    Some((index, major, minor))
}

/// Aliases (family order, plain before `[1m]`), then full names newest first.
fn order(found: std::collections::BTreeSet<String>) -> Vec<String> {
    let mut keyed: Vec<_> = found
        .into_iter()
        .filter_map(|id| model_key(&id).map(|key| (key, id)))
        .collect();
    keyed.sort_by(|(a, a_id), (b, b_id)| {
        let a_alias = a.1 == u32::MAX;
        let b_alias = b.1 == u32::MAX;
        b_alias
            .cmp(&a_alias)
            .then_with(|| {
                if a_alias {
                    a.0.cmp(&b.0)
                } else {
                    // newest first within a family, families in alias order
                    a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2))
                }
            })
            .then_with(|| a_id.ends_with("[1m]").cmp(&b_id.ends_with("[1m]")))
            .then_with(|| a_id.cmp(b_id))
    });
    keyed.into_iter().map(|(_, id)| id).collect()
}

/// What the cache file holds: the ids found for one version.
#[derive(Debug, Serialize, Deserialize)]
struct Cached {
    version: String,
    ids: Vec<String>,
}

/// Where the discovery cache lives: `<home>/.shprd/cache`, under the home the
/// service or the CLI already resolved (`--home`, `$SHPRD_HOME`, else `$HOME`).
///
/// This reads no environment variable, so a test that passes a temp home can
/// never write under the person's real one.
pub fn cache_dir(home: &Path) -> PathBuf {
    home.join(".shprd").join("cache")
}

/// The ids found in `spec`'s installed binary, or an empty list when it cannot
/// be found, run or read.
///
/// `claude --version` names the version; a cache file under `cache_dir` with
/// that version answers without reading the binary, and a fresh scan is written
/// back. A scan that finds nothing is not cached, so the next look tries again.
pub fn discover_ids(spec: &HarnessSpec, path_env: &str, cache_dir: Option<&Path>) -> Vec<String> {
    let Some(binary) = detect::find_binary(&spec.detect.binary, path_env) else {
        return Vec::new();
    };
    let Ok(output) =
        detect::run_with_timeout(&binary, &spec.detect.version_args, &[], VERSION_TIMEOUT)
    else {
        return Vec::new();
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Some(version) = stdout.split_whitespace().next().map(str::to_owned) else {
        return Vec::new();
    };
    let cache_file = cache_dir.map(|dir| dir.join(CACHE_FILE));
    if let Some(file) = &cache_file
        && let Ok(text) = std::fs::read_to_string(file)
        && let Ok(cached) = serde_json::from_str::<Cached>(&text)
        && cached.version == version
        && !cached.ids.is_empty()
    {
        return cached.ids;
    }
    let target = binary.canonicalize().unwrap_or(binary);
    let ids = match std::fs::File::open(&target).and_then(scan_ids) {
        Ok(ids) => ids,
        Err(_) => return Vec::new(),
    };
    if !ids.is_empty()
        && let Some(file) = &cache_file
        && let Ok(text) = serde_json::to_string(&Cached {
            version,
            ids: ids.clone(),
        })
    {
        // A cache that cannot be written only costs the next look a rescan.
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, text);
    }
    ids
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// A binary-like blob: NUL-separated strings with junk between them.
    fn blob(strings: &[&str]) -> Vec<u8> {
        let mut out = vec![0x7f, 0x45, 0x4c, 0x46, 0, 1, 2];
        for text in strings {
            out.extend_from_slice(text.as_bytes());
            out.push(0);
        }
        out
    }

    #[test]
    fn finds_aliases_and_new_full_names_and_leaves_retired_ones() {
        let data = blob(&[
            "opus",
            "sonnet[1m]",
            "sonnet",
            "fable",
            "haiku",
            "claude-opus-5-5",
            "claude-opus-5-6",
            "claude-opus-4-8",
            "claude-opus-4-20250514",
            "claude-sonnet-5-6[1m]",
            "claude-sonnet-5-6",
            "opusx",
            "preopus",
            "not-a-model",
        ]);
        let ids = scan_ids(data.as_slice()).unwrap();
        assert_eq!(
            ids,
            [
                "fable",
                "opus",
                "sonnet",
                "sonnet[1m]",
                "haiku",
                "claude-opus-5-6",
                "claude-opus-5-5",
                "claude-sonnet-5-6",
                "claude-sonnet-5-6[1m]",
            ]
        );
    }

    #[test]
    fn a_blob_with_no_models_yields_nothing() {
        assert!(
            scan_ids(blob(&["hello", "world"]).as_slice())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_name_split_across_two_chunks_is_still_found() {
        // Pad so the id straddles the 1 MiB read boundary.
        let mut data = vec![0u8; (1 << 20) - 6];
        data.extend_from_slice(b"claude-opus-5-6\0");
        let ids = scan_ids(data.as_slice()).unwrap();
        assert_eq!(ids, ["claude-opus-5-6"]);
    }

    #[test]
    fn the_cache_lives_under_the_home_given() {
        let home = Path::new("/private/tmp/shprd-test-2099");
        assert_eq!(cache_dir(home), home.join(".shprd").join("cache"));
    }

    /// By hand, against the Claude Code on this machine's `PATH`.
    #[test]
    #[ignore = "needs a real Claude Code install"]
    fn scans_the_installed_claude() {
        let path_env = std::env::var("PATH").unwrap_or_default();
        let spec: HarnessSpec =
            toml::from_str(include_str!("../../../data/harness/claude.toml")).unwrap();
        let ids = discover_ids(&spec, &path_env, None);
        println!("{ids:?}");
        assert!(ids.iter().any(|id| id == "opus"), "{ids:?}");
    }
}
