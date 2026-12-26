//! Which files two tasks are likely to both change.
//!
//! A task's likely files are its scope hints, plus any path its title or
//! acceptance names. A running task's real files are what its branch has
//! already changed. This module is the pure half of the file-overlap hold: it
//! reads no repository and no clock, so it is tested with fixtures. The service
//! reads git, calls [`shared_files`], and hands the planner the answer in
//! [`crate::tick::Facts::overlaps`].

use std::collections::BTreeSet;

/// The files a task is likely to change: its scope, then the paths its title and
/// acceptance lines name, normalized (no leading `./`, no trailing `/`, no
/// trailing glob), sorted and without repeats.
pub fn likely_files(title: &str, scope: &[String], acceptance: &[String]) -> Vec<String> {
    let mut found: BTreeSet<String> = BTreeSet::new();
    for hint in scope {
        if let Some(path) = normalize(hint) {
            found.insert(path);
        }
    }
    for text in std::iter::once(title).chain(acceptance.iter().map(String::as_str)) {
        for word in text.split_whitespace() {
            let word = word.trim_matches(|c: char| {
                matches!(c, '`' | '"' | '\'' | ',' | ';' | ':' | '.' | '(' | ')')
            });
            if looks_like_path(word)
                && let Some(path) = normalize(word)
            {
                found.insert(path);
            }
        }
    }
    found.into_iter().collect()
}

/// A word that is a repo path: it has a slash, or is a file name with an
/// extension. A URL, a number such as `0.1.18` and an abbreviation such as
/// `e.g.` are not.
fn looks_like_path(word: &str) -> bool {
    // `tick.rs:120` names a line; the path is what is before it.
    let word = strip_line(word);
    if word.is_empty() || word.contains("://") || word.starts_with('-') {
        return false;
    }
    let word = word.trim_end_matches('.');
    if word.contains('/') {
        return word
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '*'));
    }
    match word.rsplit_once('.') {
        Some((stem, ext)) => {
            stem.chars().count() >= 2
                && ext.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && ext.len() <= 6
                && word
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))
        }
        None => false,
    }
}

/// `path:12` and `path:12-30` read as `path`.
fn strip_line(word: &str) -> &str {
    match word.rsplit_once(':') {
        Some((path, line))
            if !line.is_empty() && line.chars().all(|c| c.is_ascii_digit() || c == '-') =>
        {
            path
        }
        _ => word,
    }
}

/// A repo-relative path in one spelling, or `None` when nothing is left.
fn normalize(raw: &str) -> Option<String> {
    let mut path = strip_line(raw.trim());
    path = path.trim_end_matches('.');
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    let path = path
        .trim_end_matches("/**")
        .trim_end_matches("/*")
        .trim_end_matches('/');
    if path.is_empty() || path == "." {
        None
    } else {
        Some(path.to_string())
    }
}

/// The changed files that fall under any of the likely paths: the same file, or
/// a file inside a likely folder. Sorted, without repeats.
pub fn shared_files(likely: &[String], changed: &[String]) -> Vec<String> {
    let mut shared: BTreeSet<String> = BTreeSet::new();
    for file in changed {
        if likely
            .iter()
            .any(|path| file == path || file.starts_with(&format!("{path}/")))
        {
            shared.insert(file.clone());
        }
    }
    shared.into_iter().collect()
}

/// How many shared files a line names before it says "and n more".
const NAMED: usize = 5;

/// The shared files as one phrase: the first few, then how many more.
pub fn files_phrase(files: &[String]) -> String {
    let mut named = files
        .iter()
        .take(NAMED)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if files.len() > NAMED {
        named.push_str(&format!(" and {} more", files.len() - NAMED));
    }
    named
}

/// The row's reason while `task` waits for `on`.
pub fn wait_reason(on: &str, files: &[String]) -> String {
    format!("Waiting on {on} · shares {}", files_phrase(files))
}

/// The one line of news the coordinator gets when `task` is held for `on`.
pub fn hold_line(task: &str, on: &str, files: &[String]) -> String {
    format!(
        "{task} waits for {on} to land: both are likely to change {}. Start {task} from its row to go ahead anyway.",
        files_phrase(files)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_and_named_paths_are_likely_files() {
        let scope = vec!["crates/b".to_string(), "docs/*".to_string()];
        let acceptance =
            vec!["Edit `README.md`, see tick.rs:12 and https://x.dev/a/b v0.1.18.".to_string()];
        assert_eq!(
            likely_files("Fix crates/a/src/lib.rs e.g. now", &scope, &acceptance),
            [
                "README.md",
                "crates/a/src/lib.rs",
                "crates/b",
                "docs",
                "tick.rs"
            ]
        );
    }

    #[test]
    fn shared_counts_files_under_a_likely_folder() {
        let likely = vec!["crates/b".to_string(), "README.md".to_string()];
        let changed = vec![
            "crates/b/x.rs".to_string(),
            "crates/bb/y.rs".to_string(),
            "README.md".to_string(),
        ];
        assert_eq!(
            shared_files(&likely, &changed),
            ["README.md", "crates/b/x.rs"]
        );
    }

    #[test]
    fn a_quoted_path_before_a_period_or_colon_is_found() {
        let acceptance = vec![
            "Edit `README.md`.".to_string(),
            "`crates/x.rs`: change it".to_string(),
        ];
        assert_eq!(
            likely_files("t", &[], &acceptance),
            ["README.md", "crates/x.rs"]
        );
    }
}
