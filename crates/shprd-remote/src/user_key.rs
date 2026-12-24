//! The user key: the person's login, as a file. It stands for "the person, not an
//! agent" at the person-only door: the desktop sends it, instead of the password,
//! with Accept and Override (and anything else that door needs later).
//!
//! The bearer token is readable by any process of the person's user, agents
//! included, so on its own it never lands a task (S34). When the person sets the
//! login password in the desktop's Settings (or types it there once), the service
//! writes a random key to `<home>/.config/shprd/user.key` (`0600`). The desktop's
//! mods read it the way they read the token and send it with Accept and Override.
//!
//! * **Set once.** It has no expiry and survives restarts of the desktop and the
//!   service.
//! * **Replaced or removed with the password.** Changing the password writes a new
//!   key; clearing it removes the key.
//! * **Never shown.** No reply carries it and nothing logs it. It is a file the
//!   person's own processes can read, by the person's choice.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::RemoteError;
use crate::fsutil::{random_hex, secret_eq, write_private};

/// The key file under `home`: `<home>/.config/shprd/user.key`.
pub fn key_file(home: &Path) -> PathBuf {
    home.join(".config").join("shprd").join("user.key")
}

/// The desktop key file under `home`: `<home>/.config/shprd/desktop.key`.
///
/// The service writes it on its own, with no login password, so a click in the
/// person's own Herdr desktop window can Accept or Override. It is accepted for
/// those two verbs alone: anything else the person-only door guards, and Accept
/// from the web or a phone, still needs the login password.
pub fn desktop_key_file(home: &Path) -> PathBuf {
    home.join(".config").join("shprd").join("desktop.key")
}

/// The user key on disk.
#[derive(Debug, Clone)]
pub struct UserKey {
    path: PathBuf,
}

impl UserKey {
    /// The key at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Where it lives.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The key, or `None` with no (or an empty) file.
    pub fn read(&self) -> Option<String> {
        fs::read_to_string(&self.path)
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    }

    /// Whether a key is in place.
    pub fn exists(&self) -> bool {
        self.read().is_some()
    }

    /// Writes a new key (32 random bytes, as hex), replacing any old one: `0600`,
    /// through a temporary file so a reader never sees half a key. The directory
    /// is created when missing and its mode is left as the person has it.
    pub fn renew(&self) -> Result<(), RemoteError> {
        let key = random_hex(32)?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|err| RemoteError::io(parent, err))?;
        }
        // A name of its own per call: two renewals at once must not share one
        // temporary file (NS32).
        let temporary = self
            .path
            .with_extension(format!("key.{}.tmp", random_hex(8)?));
        write_private(&temporary, key.as_bytes())?;
        fs::rename(&temporary, &self.path).map_err(|err| {
            let _ = fs::remove_file(&temporary);
            RemoteError::io(&self.path, err)
        })
    }

    /// Writes a key only when there is none.
    pub fn ensure(&self) -> Result<(), RemoteError> {
        if self.exists() { Ok(()) } else { self.renew() }
    }

    /// Removes the key (no file is not an error).
    pub fn remove(&self) -> Result<(), RemoteError> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(RemoteError::io(&self.path, err)),
        }
    }

    /// Whether `given` is the key, compared in constant time. With no key, nothing is.
    pub fn matches(&self, given: &str) -> bool {
        match self.read() {
            Some(key) => !given.is_empty() && secret_eq(key.as_bytes(), given.trim().as_bytes()),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_key_is_written_private_matched_replaced_and_removed() {
        let dir = tempfile::tempdir().expect("dir");
        let key = UserKey::new(key_file(dir.path()));
        assert!(!key.exists());
        assert!(!key.matches(""));
        key.ensure().expect("writes");
        let first = key.read().expect("a key");
        assert_eq!(first.len(), 64, "32 bytes as hex");
        assert!(key.matches(&first));
        assert!(!key.matches("not it"));
        assert!(!key.matches(""));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(key.path()).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        key.ensure().expect("keeps");
        assert_eq!(
            key.read().as_deref(),
            Some(first.as_str()),
            "ensure keeps the one there"
        );
        key.renew().expect("renews");
        assert!(!key.matches(&first), "a change replaces it");
        key.remove().expect("removes");
        assert!(!key.exists());
        key.remove().expect("removing nothing is fine");
    }
}
