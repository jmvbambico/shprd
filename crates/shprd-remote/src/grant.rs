//! Accept grants: what the desktop presents, instead of the password, to land or
//! override a task over the token door.
//!
//! The bearer token is readable by any process of the person's user, agents
//! included, so on its own it never lands a task (S34). The person proves they
//! are the person once, by typing the login password in the desktop's Settings,
//! and the service answers with a grant: a random secret the desktop keeps in
//! memory only. Accept and Override then carry the grant.
//!
//! * **Held here in memory only, as a hash.** A grant is never written to disk;
//!   a service restart ends every grant.
//! * **Short-lived.** A grant lasts [`GRANT_SECS`] (twelve hours) at most.
//! * **Ended with the password.** Changing or clearing the password ends every
//!   grant.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use sha2::{Digest, Sha256};

use crate::error::RemoteError;
use crate::fsutil::{hex, random_hex};

/// How long a grant lasts at most: twelve hours, in seconds.
pub const GRANT_SECS: u64 = 12 * 60 * 60;

/// The live grants, by the hash of the secret, with when each ends (seconds).
#[derive(Clone, Default)]
pub struct Grants {
    live: Arc<Mutex<HashMap<String, u64>>>,
}

impl std::fmt::Debug for Grants {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Hashes only, and not even those: how many is all a log needs.
        f.debug_struct("Grants")
            .field("live", &self.live.lock().map(|m| m.len()).unwrap_or(0))
            .finish()
    }
}

/// One grant as it is handed out: the secret, once, and when it ends.
#[derive(Debug, Clone)]
pub struct Grant {
    /// The secret the desktop presents. Only its hash is kept here.
    pub secret: String,
    /// When it ends, in seconds since the epoch.
    pub until: u64,
}

/// The SHA-256 of `secret` as 64 lowercase hex: how a grant is kept, and what a
/// pair is (the Accept popup computes the same in JavaScript).
pub fn digest(secret: &str) -> String {
    hex(&Sha256::digest(secret.as_bytes()))
}

impl Grants {
    /// No grants.
    pub fn new() -> Self {
        Self::default()
    }

    fn with<T>(&self, f: impl FnOnce(&mut HashMap<String, u64>) -> T) -> T {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut live)
    }

    /// A new grant, from `now` (seconds) for [`GRANT_SECS`].
    pub fn issue(&self, now: u64) -> Result<Grant, RemoteError> {
        let secret = random_hex(32)?;
        let until = now.saturating_add(GRANT_SECS);
        self.with(|live| {
            live.retain(|_, end| *end > now);
            live.insert(digest(&secret), until);
        });
        Ok(Grant { secret, until })
    }

    /// Makes a grant of a secret the desktop holds and this service never sees:
    /// `hash` is its SHA-256 (64 lowercase hex). The Accept popup keeps the secret
    /// in its own memory and hands only the hash to Settings, which sends it with
    /// the password. Anything that is not such a hash is refused (`false`).
    pub fn pair(&self, hash: &str, now: u64) -> bool {
        let ok = hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if ok {
            let until = now.saturating_add(GRANT_SECS);
            self.with(|live| {
                live.retain(|_, end| *end > now);
                live.insert(hash.to_string(), until);
            });
        }
        ok
    }

    /// Whether `secret` is a grant still within its time at `now`.
    pub fn check(&self, secret: &str, now: u64) -> bool {
        if secret.is_empty() {
            return false;
        }
        let wanted = digest(secret);
        self.with(|live| {
            live.retain(|_, end| *end > now);
            live.iter()
                .any(|(hash, _)| crate::secret_eq(hash.as_bytes(), wanted.as_bytes()))
        })
    }

    /// Whether `hash` (a pairing) is a grant still within its time at `now`.
    pub fn has_hash(&self, hash: &str, now: u64) -> bool {
        self.with(|live| live.get(hash).is_some_and(|end| *end > now))
    }

    /// Ends one grant: `secret` (a grant handed out) and `hash` (a pairing), either may be empty.
    pub fn revoke(&self, secret: &str, hash: &str) {
        let by_secret = (!secret.is_empty()).then(|| digest(secret));
        self.with(|live| {
            if let Some(key) = by_secret {
                live.remove(&key);
            }
            if !hash.is_empty() {
                live.remove(hash);
            }
        });
    }

    /// Ends every grant (the password changed or was cleared).
    pub fn revoke_all(&self) {
        self.with(HashMap::clear);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_grant_works_until_it_ends_and_nothing_else_does() {
        let grants = Grants::new();
        let grant = grants.issue(1_000).expect("issues");
        assert_eq!(grant.until, 1_000 + GRANT_SECS);
        assert_eq!(grant.secret.len(), 64);
        assert!(grants.check(&grant.secret, 1_000));
        assert!(grants.check(&grant.secret, 1_000 + GRANT_SECS - 1));
        assert!(!grants.check(&grant.secret, 1_000 + GRANT_SECS));
        assert!(!grants.check("", 1_000));
        assert!(!grants.check("not a grant", 1_000));
    }

    #[test]
    fn a_paired_hash_makes_its_secret_a_grant_and_nothing_else_is_paired() {
        let grants = Grants::new();
        let secret = "the popup's own secret";
        assert!(grants.pair(&digest(secret), 5));
        assert!(grants.check(secret, 5));
        assert!(
            !grants.check(&digest(secret), 5),
            "the hash itself is no grant"
        );
        assert!(!grants.pair("short", 5));
        assert!(!grants.pair(&"Z".repeat(64), 5));
        assert!(grants.pair(&digest(secret), 5));
        let other = grants.issue(5).expect("issues");
        grants.revoke("", &digest(secret));
        assert!(!grants.check(secret, 5), "Lock ends the pairing");
        assert!(grants.check(&other.secret, 5), "and only it");
        grants.revoke(&other.secret, "");
        assert!(!grants.check(&other.secret, 5));
    }

    #[test]
    fn revoking_ends_every_grant() {
        let grants = Grants::new();
        let a = grants.issue(10).expect("issues");
        let b = grants.issue(10).expect("issues");
        assert_ne!(a.secret, b.secret);
        grants.revoke_all();
        assert!(!grants.check(&a.secret, 10));
        assert!(!grants.check(&b.secret, 10));
    }

    #[test]
    fn the_debug_form_carries_no_secret() {
        let grants = Grants::new();
        let grant = grants.issue(10).expect("issues");
        assert!(!format!("{grants:?}").contains(&grant.secret));
    }
}
