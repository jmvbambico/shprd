//! `shprd setup`: link the shprd plugin into herdr and bind its keys.
//!
//! Two steps, both safe to repeat:
//!
//! 1. **Link the plugin** with `herdr plugin link <folder>`. The folder is
//!    `--plugin-dir`, else `--repo`'s `host/herdr-tui`, else a copy of the
//!    manifest this binary carries, written under the data home
//!    (`<data>/shprd/herdr-plugin/`), so an installed `shprd` needs no checkout.
//!    A plugin herdr already lists as `shprd` is not linked again.
//! 2. **Bind the keys** in herdr's `config.toml` between a `# >>> shprd` and a
//!    `# <<< shprd` marker line. Only that block is ever written; every other
//!    line is kept byte for byte. A re-run with the same block writes nothing.
//!
//! `--dry-run` prints both changes and touches nothing. Every path is carried in
//! as a value (the herdr binary, its config file, the plugin folder), so a test
//! points them all at a private home.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::anyhow;

use crate::cli::SetupArgs;
use crate::ctx::{CliError, resolve_config_home, resolve_data_home, resolve_home};

/// The opening marker line of the block this verb owns.
pub const BEGIN: &str = "# >>> shprd";
/// The closing marker line of the block this verb owns.
pub const END: &str = "# <<< shprd";
/// The plugin manifest this binary carries.
const PLUGIN_TOML: &str = include_str!("../../../../host/herdr-tui/herdr-plugin.toml");

/// The keys: (key, plugin action, description).
const KEYS: &[(&str, &str, &str)] = &[
    ("prefix+t", "shprd.open-tasks", "shprd tasks"),
    ("prefix+c", "shprd.open-chat", "shprd chat"),
    ("prefix+q", "shprd.open-asks", "shprd asks"),
    ("prefix+S", "shprd.open-settings", "shprd settings"),
];

/// The marker block, ending in a newline.
pub fn key_block() -> String {
    let mut out = format!("{BEGIN} (added by `shprd setup`; edit outside this block only)\n");
    for (key, command, description) in KEYS {
        out.push_str(&format!(
            "[[keys.command]]\nkey = \"{key}\"\ntype = \"plugin_action\"\ncommand = \"{command}\"\ndescription = \"{description}\"\n"
        ));
    }
    out.push_str(END);
    out.push('\n');
    out
}

/// Returns `config` with the shprd block set to `block`: replaced in place when
/// the markers exist, appended otherwise. Lines outside the markers are kept.
pub fn merge_block(config: &str, block: &str) -> Result<String, String> {
    let lines: Vec<&str> = config.split_inclusive('\n').collect();
    let begin = lines.iter().position(|l| l.starts_with(BEGIN));
    let end = lines.iter().position(|l| l.trim_end() == END);
    match (begin, end) {
        (Some(b), Some(e)) if b < e => {
            let mut out: String = lines[..b].concat();
            out.push_str(block);
            out.push_str(&lines[e + 1..].concat());
            Ok(out)
        }
        (None, None) => {
            let mut out = config.to_string();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(block);
            Ok(out)
        }
        _ => Err(format!(
            "the herdr config has an unpaired `{BEGIN}`/`{END}` marker; fix it by hand"
        )),
    }
}

/// Runs `shprd setup`.
pub fn run(args: &SetupArgs, home: Option<&Path>, json: bool) -> Result<(), CliError> {
    let home = resolve_home(home)?;
    let config = args
        .herdr_config
        .clone()
        .unwrap_or_else(|| resolve_config_home(&home).join("herdr").join("config.toml"));
    let herdr = args
        .herdr_bin
        .clone()
        .unwrap_or_else(|| PathBuf::from("herdr"));
    let plugin_dir = match (&args.plugin_dir, &args.repo_dir) {
        (Some(dir), _) => dir.clone(),
        (None, Some(repo)) => repo.join("host").join("herdr-tui"),
        (None, None) => resolve_data_home(&home).join("shprd").join("herdr-plugin"),
    };
    let embedded = args.plugin_dir.is_none() && args.repo_dir.is_none();

    let existing = match fs::read_to_string(&config) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(CliError::other(anyhow!(
                "reading {}: {e}",
                config.display()
            )));
        }
    };
    let merged = merge_block(&existing, &key_block()).map_err(|m| CliError::other(anyhow!(m)))?;
    let config_changes = merged != existing;
    let linked = herdr_lists_shprd(&herdr);

    // Every program a pane or event runs must be on PATH, or each pane would
    // open to "command not found".
    let missing = missing_programs(PLUGIN_TOML, std::env::var_os("PATH").as_deref());
    if !missing.is_empty() && !args.dry_run {
        return Err(CliError::other(anyhow!(
            "{} not found on PATH: the herdr plugin runs it for every pane; install it next to shprd, then run `shprd setup` again",
            missing.join(", ")
        )));
    }

    let mut report = Vec::new();
    for program in &missing {
        report.push(format!(
            "missing: `{program}` is not on PATH (the plugin's panes run it); setup will refuse until it is installed"
        ));
    }
    report.push(if linked {
        "plugin: already linked in herdr".to_string()
    } else {
        format!("plugin: herdr plugin link {}", plugin_dir.display())
    });
    report.push(if config_changes {
        format!("keys: write the shprd block into {}", config.display())
    } else {
        format!("keys: {} already up to date", config.display())
    });

    if args.dry_run {
        report.push("dry run: nothing written".to_string());
        if config_changes {
            report.push(format!("--- block\n{}", key_block().trim_end()));
        }
    } else {
        if !linked {
            if embedded {
                fs::create_dir_all(&plugin_dir)
                    .and_then(|()| fs::write(plugin_dir.join("herdr-plugin.toml"), PLUGIN_TOML))
                    .map_err(|e| CliError::other(anyhow!("{}: {e}", plugin_dir.display())))?;
            }
            let status = shprd_core::spawn::output_timeout(
                Command::new(&herdr)
                    .args(["plugin", "link"])
                    .arg(&plugin_dir),
                std::time::Duration::from_secs(60),
            )
            .map(|out| out.status)
            .map_err(|e| CliError::other(anyhow!("running {}: {e}", herdr.display())))?;
            if !status.success() {
                return Err(CliError::other(anyhow!(
                    "`herdr plugin link` failed: {status}"
                )));
            }
        }
        if config_changes {
            if let Some(parent) = config.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| CliError::other(anyhow!("{}: {e}", parent.display())))?;
            }
            // The file is rewritten in place, so the person's own is kept first.
            if config.exists() {
                let mut backup = config.clone().into_os_string();
                backup.push(".shprd-bak");
                let backup = PathBuf::from(backup);
                if !backup.exists() {
                    fs::copy(&config, &backup)
                        .map_err(|e| CliError::other(anyhow!("{}: {e}", backup.display())))?;
                }
            }
            fs::write(&config, &merged)
                .map_err(|e| CliError::other(anyhow!("{}: {e}", config.display())))?;
        }
    }
    if json {
        println!(
            "{}",
            serde_json::json!({
                "dry_run": args.dry_run,
                "plugin_linked": linked,
                "plugin_dir": plugin_dir,
                "config": config,
                "config_changed": config_changes,
            })
        );
    } else {
        for line in report {
            println!("{line}");
        }
    }
    Ok(())
}

/// The programs the manifest's panes and events run (first word of each
/// `command`), de-duplicated. Actions run `herdr`, which `--herdr-bin` names.
pub fn manifest_programs(manifest: &str) -> Vec<String> {
    let Ok(doc) = toml::from_str::<toml::Table>(manifest) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for table in ["panes", "events"] {
        for entry in doc
            .get(table)
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let program = entry
                .get("command")
                .and_then(|c| c.as_array())
                .and_then(|c| c.first())
                .and_then(|p| p.as_str());
            if let Some(p) = program
                && !out.iter().any(|o| o == p)
            {
                out.push(p.to_string());
            }
        }
    }
    out
}

/// The manifest's programs that no folder of `path` holds as an executable file.
pub fn missing_programs(manifest: &str, path: Option<&std::ffi::OsStr>) -> Vec<String> {
    use std::os::unix::fs::PermissionsExt;
    let dirs: Vec<PathBuf> = path
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    manifest_programs(manifest)
        .into_iter()
        .filter(|prog| {
            !dirs.iter().any(|d| {
                fs::metadata(d.join(prog))
                    .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false)
            })
        })
        .collect()
}

/// True when `herdr plugin list` names a `shprd` plugin. A herdr that cannot
/// be run counts as "not linked", and the link step then reports the error.
fn herdr_lists_shprd(herdr: &Path) -> bool {
    shprd_core::spawn::output_timeout(
        Command::new(herdr).args(["plugin", "list"]),
        std::time::Duration::from_secs(60),
    )
    .map(|out| out.status.success() && output_names_shprd(&String::from_utf8_lossy(&out.stdout)))
    .unwrap_or(false)
}

/// True when any token of the list output (plain text, a table or JSON) is
/// exactly `shprd`.
fn output_names_shprd(text: &str) -> bool {
    text.split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')))
        .any(|t| t == "shprd")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn appends_then_is_idempotent_and_keeps_other_lines() {
        let base = "a = 1\n[[keys.command]]\nkey = \"x\"\n";
        let once = merge_block(base, &key_block()).unwrap();
        assert!(once.starts_with(base));
        assert!(once.contains(BEGIN) && once.contains(END));
        assert_eq!(merge_block(&once, &key_block()).unwrap(), once);
    }

    #[test]
    fn replaces_in_place_and_keeps_surroundings() {
        let text = format!("top = 1\n{BEGIN} old\nstale\n{END}\nbottom = 2\n");
        let out = merge_block(&text, &key_block()).unwrap();
        assert!(out.starts_with("top = 1\n") && out.ends_with("bottom = 2\n"));
        assert!(!out.contains("stale"));
    }

    #[test]
    fn list_output_formats_are_recognised() {
        assert!(output_names_shprd("- shprd (linked)\n"));
        assert!(output_names_shprd("NAME  PATH\nshprd  /x/y\n"));
        assert!(output_names_shprd("[{\"name\": \"shprd\", \"id\":1}]"));
        assert!(!output_names_shprd("- shprd-other\n- foo\n"));
        assert!(!output_names_shprd(""));
    }

    /// Every command in the shipped manifest runs something that exists.
    #[test]
    fn manifest_commands_exist() {
        use clap::CommandFactory;
        let doc: toml::Table = toml::from_str(PLUGIN_TOML).unwrap();
        let panes: Vec<&str> = doc["panes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect();
        assert_eq!(panes, shprd_tui::app::VIEWS, "one pane per TUI view");
        let cli = crate::cli::Cli::command();
        let words = |e: &toml::Value| -> Vec<String> {
            e["command"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| w.as_str().unwrap().to_string())
                .collect()
        };
        for pane in doc["panes"].as_array().unwrap() {
            let cmd = words(pane);
            assert_eq!(cmd[0], "shprd-tui");
            assert_eq!(cmd.len(), 2, "shprd-tui takes exactly the view");
            assert!(shprd_tui::app::VIEWS.contains(&cmd[1].as_str()), "{cmd:?}");
            assert_eq!(cmd[1], pane["id"].as_str().unwrap());
        }
        for action in doc["actions"].as_array().unwrap() {
            let cmd = words(action);
            assert_eq!(&cmd[..4], ["herdr", "plugin", "pane", "open"]);
            let entry = &cmd[cmd.iter().position(|w| w == "--entrypoint").unwrap() + 1];
            assert!(panes.contains(&entry.as_str()), "{cmd:?}");
        }
        for event in doc
            .get("events")
            .and_then(|e| e.as_array())
            .into_iter()
            .flatten()
        {
            let cmd = words(event);
            assert_eq!(cmd[0], "shprd");
            let mut c = &cli;
            for w in &cmd[1..] {
                match c.find_subcommand(w) {
                    Some(next) => c = next,
                    None => break,
                }
            }
            assert!(
                c.get_name() != cli.get_name(),
                "no such subcommand: {cmd:?}"
            );
        }
    }

    #[test]
    fn missing_programs_checks_path() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            missing_programs(PLUGIN_TOML, Some(dir.path().as_os_str())),
            ["shprd-tui"]
        );
        let bin = dir.path().join("shprd-tui");
        fs::write(&bin, "#!/bin/sh\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(missing_programs(PLUGIN_TOML, Some(dir.path().as_os_str())).is_empty());
        assert_eq!(missing_programs(PLUGIN_TOML, None), ["shprd-tui"]);
    }

    #[test]
    fn unpaired_marker_is_refused() {
        assert!(merge_block(&format!("{BEGIN}\n"), &key_block()).is_err());
    }

    #[test]
    fn block_parses_as_toml() {
        let doc: toml::Value = toml::from_str(&key_block()).unwrap();
        assert_eq!(doc["keys"]["command"].as_array().unwrap().len(), KEYS.len());
    }
}
