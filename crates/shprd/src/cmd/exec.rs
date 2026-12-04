//! `shprd exec --private -- <cmd>`: run a command away from the person's live
//! Herdr and the live shprd home.
//!
//! The environment is rebuilt from the caller's: every `HERDR_*`, `HC_*` and
//! `TUIOS_*` variable, `SHPRD_HOME`, `SHPRD_DATA_DIR` and the `XDG_*_HOME`
//! family are removed and `HOME` is a fresh folder. When any variable that is
//! left still names a live path, the run is refused and nothing starts.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, anyhow};

use crate::cli::ExecArgs;
use crate::ctx::CliError;

/// Variable-name prefixes that are always removed.
const PREFIXES: &[&str] = &["HERDR_", "HC_", "TUIOS_"];
/// Variable names that are always removed.
const NAMES: &[&str] = &[
    "SHPRD_HOME",
    "SHPRD_DATA_DIR",
    "XDG_STATE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
];

/// Paths under the real home that belong to the live Herdr and shprd.
fn live_paths(real_home: &str, vars: &[(String, String)]) -> Vec<String> {
    let home = real_home.trim_end_matches('/');
    let mut paths: Vec<String> = [
        ".shprd",
        ".config/herdr-app",
        ".config/shprd",
        ".local/state/shprd",
        ".local/share/shprd",
    ]
    .iter()
    .map(|rel| format!("{home}/{rel}"))
    .collect();
    for (key, value) in vars {
        if (key == "SHPRD_HOME" || key == "SHPRD_DATA_DIR" || key == "HERDR_APP_HOME")
            && !value.is_empty()
        {
            let value = value.trim_end_matches('/');
            // A worker's SHPRD_HOME is the person's home by default: that
            // folder holds the whole session (PATH, PWD), so only the state
            // folders under it (listed above) are live, not the bare home.
            if home == value || (!value.is_empty() && home.starts_with(&format!("{value}/"))) {
                continue;
            }
            paths.push(value.to_string());
        }
    }
    paths
}

/// Whether `value` names `live`. A worker's own worktree lives under
/// `<live>/wt/`, so a path there is not the live home.
fn names_live(value: &str, live: &str) -> bool {
    if live.len() <= 1 {
        return false;
    }
    value.match_indices(live).any(|(at, _)| {
        let rest = &value[at + live.len()..];
        !(rest.starts_with("/wt/") || rest.starts_with("/wt:") || rest == "/wt")
    })
}

/// The environment the child gets: `vars` with the live names removed and
/// `HOME` set to `private_home`. Refuses when a remaining value names a live
/// path.
pub fn private_env(
    vars: &[(String, String)],
    private_home: &Path,
) -> anyhow::Result<Vec<(String, String)>> {
    let real_home = vars
        .iter()
        .find(|(k, _)| k == "HOME")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let live = live_paths(real_home, vars);
    let mut out: Vec<(String, String)> = vars
        .iter()
        .filter(|(k, _)| {
            k != "HOME"
                && !NAMES.contains(&k.as_str())
                && !PREFIXES.iter().any(|p| k.starts_with(p))
        })
        .cloned()
        .collect();
    for (key, value) in &out {
        if let Some(path) = live.iter().find(|p| names_live(value, p)) {
            return Err(anyhow!(
                "refused: {key} still names the live path {path}; unset it or pass a private one"
            ));
        }
    }
    out.push(("HOME".into(), private_home.display().to_string()));
    Ok(out)
}

/// Makes the private home under `/private/tmp` (the system temp folder when
/// that does not exist) and refuses a path that goes through a symlink.
fn make_private_home() -> anyhow::Result<PathBuf> {
    let base = if Path::new("/private/tmp").is_dir() {
        PathBuf::from("/private/tmp")
    } else {
        std::env::temp_dir()
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = base.join(format!("shprd-exec-{}-{nanos}", std::process::id()));
    std::fs::create_dir(&dir).with_context(|| format!("create {}", dir.display()))?;
    let real = dir.canonicalize().context("resolve the private home")?;
    if real != dir {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(anyhow!(
            "refused: the private home {} is under a symlinked path ({})",
            dir.display(),
            real.display()
        ));
    }
    Ok(dir)
}

/// Runs the verb: builds the private environment, runs the command, removes
/// the private home and exits with the command's status.
pub fn run(args: &ExecArgs) -> Result<(), CliError> {
    if !args.private {
        return Err(CliError::Invalid(anyhow!(
            "exec needs --private: `shprd exec --private -- <cmd>`"
        )));
    }
    let vars: Vec<(String, String)> = std::env::vars().collect();
    let home = make_private_home().map_err(CliError::Invalid)?;
    let result = (|| {
        let env = private_env(&vars, &home)?;
        let (program, rest) = args
            .command
            .split_first()
            .ok_or_else(|| anyhow!("no command given"))?;
        Command::new(program)
            .args(rest)
            .env_clear()
            .envs(env)
            .status()
            .with_context(|| format!("run {program}"))
    })();
    let _ = std::fs::remove_dir_all(&home);
    match result {
        Ok(status) => match status.code() {
            Some(0) => Ok(()),
            Some(code) => std::process::exit(code),
            None => std::process::exit(1),
        },
        Err(err) if err.to_string().starts_with("refused:") => Err(CliError::Invalid(err)),
        Err(err) => Err(CliError::Other(err)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn v(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn child_environment_holds_none_of_the_live_names() {
        let vars = v(&[
            ("HOME", "/Users/x"),
            ("PATH", "/usr/bin"),
            ("HERDR_SOCKET_PATH", "/Users/x/.config/herdr-app/s"),
            ("HC_SESSION", "1"),
            ("TUIOS_PANE", "2"),
            ("SHPRD_HOME", "/Users/x/.shprd"),
            ("SHPRD_DATA_DIR", "/Users/x/d"),
            ("XDG_STATE_HOME", "/Users/x/.local/state"),
        ]);
        let out = private_env(&vars, Path::new("/private/tmp/p")).unwrap();
        for (k, _) in &out {
            assert!(
                !k.starts_with("HERDR_") && !k.starts_with("HC_") && !k.starts_with("TUIOS_"),
                "{k}"
            );
            assert!(!NAMES.contains(&k.as_str()), "{k}");
        }
        assert!(out.contains(&("HOME".into(), "/private/tmp/p".into())));
        assert!(out.contains(&("PATH".into(), "/usr/bin".into())));
    }

    #[test]
    fn a_worktree_under_the_live_home_is_not_a_live_path() {
        let vars = v(&[
            ("HOME", "/Users/x"),
            ("PWD", "/Users/x/.shprd/wt/repo/m1/T-1"),
        ]);
        assert!(private_env(&vars, Path::new("/private/tmp/p")).is_ok());
    }

    #[test]
    fn a_worker_env_with_shprd_home_set_to_the_home_runs() {
        let vars = v(&[
            ("HOME", "/Users/x"),
            ("SHPRD_HOME", "/Users/x"),
            ("PATH", "/Users/x/.cargo/bin:/usr/bin"),
            ("PWD", "/Users/x/.shprd/wt/repo/m1/T-1"),
            ("SHPRD_REPO", "/Users/x/projects/repo"),
        ]);
        assert!(private_env(&vars, Path::new("/private/tmp/p")).is_ok());
        // The live state folders and the live Herdr are still refused.
        let live = v(&[
            ("HOME", "/Users/x"),
            ("SHPRD_HOME", "/Users/x"),
            ("OTHER", "/Users/x/.local/state/shprd/run"),
        ]);
        assert!(private_env(&live, Path::new("/private/tmp/p")).is_err());
        let herdr = v(&[
            ("HOME", "/Users/x"),
            ("SHPRD_HOME", "/Users/x"),
            ("SOCK", "/Users/x/.config/herdr-app/s"),
        ]);
        assert!(private_env(&herdr, Path::new("/private/tmp/p")).is_err());
        let hc = v(&[
            ("HOME", "/Users/x"),
            ("SHPRD_HOME", "/Users/x"),
            ("HERDR_APP_HOME", "/srv/herdr"),
            ("X", "/srv/herdr/s"),
        ]);
        assert!(private_env(&hc, Path::new("/private/tmp/p")).is_err());
    }

    #[test]
    fn a_live_path_left_in_the_environment_refuses() {
        let vars = v(&[
            ("HOME", "/Users/x"),
            ("SOME_DIR", "/Users/x/.local/state/shprd/run"),
        ]);
        let err = private_env(&vars, Path::new("/private/tmp/p")).unwrap_err();
        assert!(err.to_string().starts_with("refused:"), "{err}");
        let vars = v(&[
            ("HOME", "/Users/x"),
            ("SHPRD_HOME", "/srv/live"),
            ("OTHER", "/srv/live/db"),
        ]);
        assert!(private_env(&vars, Path::new("/private/tmp/p")).is_err());
    }
}
