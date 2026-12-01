//! Reading, editing and writing the settings file.
//!
//! A write edits the document rather than rewriting it, so comments and keys the
//! verb does not own survive, and it validates the edited text before the file is
//! touched: a change that would leave the file unreadable, or that names a key
//! the file may not hold, writes nothing at all. The text goes to a fresh file
//! beside the target and is renamed over it, so the settings file is never seen
//! half-written.
//!
//! Only the person's own file is written. A repository's committed
//! `.shprd/settings.toml` is read and never edited from here: changing it is a
//! commit in that repository, which is what keeps a repo-committed file a
//! deliberate act rather than a side effect.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use toml_edit::{Array, DocumentMut, Item, Table, Value as EditValue};

use super::{File, Key, Scope, SettingsError, Value};

/// Apply one change to the settings file at `path` and write it back.
///
/// [`None`] removes the key. The file is created when it does not exist yet, and
/// stamped with `version = 1`. `expected` is the text the caller read before it
/// decided on the change: a file that no longer holds it was changed by someone
/// else in the meantime, and is refused rather than replaced.
pub(super) fn edit(
    path: &Path,
    scope: &Scope,
    key: &Key,
    change: Option<&Value>,
    expected: Option<&str>,
) -> Result<(), SettingsError> {
    // A read, an edit and a rename are not one step: two changes at once (the
    // web UI and a verb) both read the old text and the second rename loses the
    // first one. The sidecar lock serialises them, and the `expected` check
    // below then refuses a writer that still saw the text someone else moved.
    // A lock file that cannot be made still edits: the check is what keeps the
    // file whole, and failing closed here would make settings unwritable.
    let _lock = lock_beside(path);
    let existing = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(source) => {
            return Err(SettingsError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if expected != Some(existing.as_str()) && !(expected.is_none() && existing.is_empty()) {
        return Err(SettingsError::Changed {
            path: path.to_path_buf(),
        });
    }
    let mut document = match existing.parse::<DocumentMut>() {
        Ok(document) => document,
        Err(source) => {
            return Err(SettingsError::InFile {
                path: path.to_path_buf(),
                source: Box::new(SettingsError::Document {
                    source: Box::new(source),
                }),
            });
        }
    };

    let segments = segments_of(scope, key);
    let (last, parents) = match segments.split_last() {
        Some(split) => split,
        None => {
            return Err(SettingsError::BadValue {
                key: key.name(),
                reason: "has no key to write".to_owned(),
            });
        }
    };
    let mut table = document.as_table_mut();
    for name in parents {
        table = child(table, name)?;
    }
    match change {
        Some(value) => {
            table[last.as_str()] = Item::Value(edit_value(value));
        }
        None => {
            table.remove(last.as_str());
        }
    }
    prune(document.as_table_mut());
    document["version"] = toml_edit::value(i64::from(super::VERSION));

    let text = document.to_string();
    // The edited text has to read back as a settings file before it is written:
    // a write must never be the reason a file stops loading.
    File::parse(&text).map_err(|source| SettingsError::InFile {
        path: path.to_path_buf(),
        source: Box::new(source),
    })?;
    write_atomic(path, &text)
}

/// The document path of a key: `[repos.<name>].` in front of the key's segments
/// when the scope is one repository's entry.
fn segments_of(scope: &Scope, key: &Key) -> Vec<String> {
    let mut segments = Vec::new();
    if let Scope::Repo(name) = scope {
        segments.push("repos".to_owned());
        segments.push(name.clone());
    }
    segments.extend(key.name().split('.').map(str::to_owned));
    segments
}

/// The table under `name`, created when it is missing.
///
/// A table this edit creates is implicit, so writing `roles.docs.agent` leaves
/// `[roles.docs]` behind rather than an empty `[roles]` header above it.
fn child<'a>(table: &'a mut Table, name: &str) -> Result<&'a mut Table, SettingsError> {
    table
        .entry(name)
        .or_insert_with(|| {
            let mut created = Table::new();
            created.set_implicit(true);
            Item::Table(created)
        })
        .as_table_mut()
        .ok_or_else(|| SettingsError::BadValue {
            key: name.to_owned(),
            reason: "is not a table, so it cannot be edited".to_owned(),
        })
}

/// Remove the tables the edit left empty, so an unset key leaves no trace.
fn prune(table: &mut Table) {
    let names: Vec<String> = table.iter().map(|(name, _)| name.to_owned()).collect();
    for name in names {
        let emptied = match table.get_mut(&name).and_then(Item::as_table_mut) {
            Some(child) => {
                prune(child);
                child.is_empty()
            }
            None => false,
        };
        if emptied {
            table.remove(&name);
        }
    }
}

/// One settings value as a TOML value.
fn edit_value(value: &Value) -> EditValue {
    match value {
        Value::Text(text) => EditValue::from(text.as_str()),
        Value::Number(number) => EditValue::from(*number),
        Value::Switch(on) => EditValue::from(*on),
        Value::List(items) => {
            let mut array = Array::new();
            for item in items {
                array.push(item.as_str());
            }
            EditValue::Array(array)
        }
    }
}

/// Takes an exclusive advisory lock on `<path>.lock`, if it can.
///
/// The handle is returned rather than a guard type so the caller keeps it only
/// as long as it edits; dropping it releases the lock, however the function
/// ends. A folder or file that refuses the lock answers `None`, and the edit
/// goes on: the stale-text check still refuses an edit that would lose a
/// change, and settings that cannot be written at all are worse than one that
/// can.
fn lock_beside(path: &Path) -> Option<fs::File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).ok()?;
    }
    let lock = path.with_extension("toml.lock");
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
        .ok()?;
    // Half a minute: a web request and a verb that both write settings are
    // short, and a holder that hung must not freeze every other writer.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => return None,
        }
    }
}

/// Write `text` to `path` through a fresh file beside it, then rename it in.
fn write_atomic(path: &Path, text: &str) -> Result<(), SettingsError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| SettingsError::Write {
        path: parent.to_path_buf(),
        source,
    })?;
    // The process id is not enough: two writers in one process (the web UI and a
    // verb) would share the temp file and one rename would take the other's.
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp: PathBuf = parent.join(format!(
        ".{}.{}-{}.tmp",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "settings.toml".to_owned()),
        std::process::id(),
        unique
    ));
    let written = fs::File::create(&temp).and_then(|mut file| {
        file.write_all(text.as_bytes())?;
        file.sync_all()
    });
    if let Err(source) = written {
        let _ = fs::remove_file(&temp);
        return Err(SettingsError::Write { path: temp, source });
    }
    if let Err(source) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(SettingsError::Write {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}
