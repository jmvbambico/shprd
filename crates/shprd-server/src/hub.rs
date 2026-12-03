//! Change notifications: one counter, one wake-up and one file.
//!
//! Every writer that appends through the service publishes the new sequence
//! here, and every long poll and socket waits on it. The log stays the source
//! of truth: a waiter that wakes reads the log, so an event appended by another
//! process is still delivered, only one tick later.
//!
//! A Herdr desktop mod cannot subscribe at all: its `fetch` is buffered and it has
//! no `WebSocket` or `EventSource` (M7ef §2.11 measured it on a real window). So a
//! publish also rewrites the change file ([`crate::changes`]) that a mod follows
//! with `watchFolder`. That file is a hint for a watcher, the wake-up is what the
//! long poll uses, and neither of them is ever the record.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tokio::sync::Notify;

/// The service's change counter, its wake-up, and the file it touches.
#[derive(Debug, Clone, Default)]
pub struct Hub {
    last: Arc<AtomicU64>,
    notify: Arc<Notify>,
    /// Set when the service is shutting down: long polls and sockets end.
    closing: Arc<AtomicBool>,
    /// The state directory whose change file a publish rewrites, when the service
    /// was given one. A hub a test makes by hand touches no file.
    state_dir: Option<Arc<PathBuf>>,
    /// How many transcript pokes there have been.
    chat: Arc<AtomicU64>,
    /// The `stamp` of the last write that was not a transcript poke, held here so a
    /// poke never has to read it back (a file that cannot be read must not turn a
    /// poke into a settings change).
    stamp: Arc<AtomicU64>,
}

impl Hub {
    /// A hub whose counter starts at zero and that touches no file.
    pub fn new() -> Self {
        Self::default()
    }

    /// A hub that also keeps `<state_dir>/changes` up to date for a watching mod.
    ///
    /// The service builds its hub this way: the file is what makes a Herdr mod's
    /// `watchFolder` arm work at all, since that runtime has no stream to read.
    pub fn touching(state_dir: impl Into<PathBuf>) -> Self {
        let state_dir = state_dir.into();
        let initial_stamp = crate::changes::Touch::read(&state_dir).map_or_else(
            || shprd_core::log::Clock::now_ms(&shprd_core::log::SystemClock),
            |held| held.stamp.unwrap_or(held.at_ms),
        );
        Self {
            last: Arc::new(AtomicU64::new(0)),
            notify: Arc::new(Notify::new()),
            closing: Arc::new(AtomicBool::new(false)),
            state_dir: Some(Arc::new(state_dir)),
            chat: Arc::new(AtomicU64::new(0)),
            stamp: Arc::new(AtomicU64::new(initial_stamp)),
        }
    }

    /// The state directory this hub touches, when it touches one.
    pub fn change_dir(&self) -> Option<&Path> {
        self.state_dir.as_deref().map(PathBuf::as_path)
    }

    /// Records that the log now reaches `seq` and wakes every waiter.
    ///
    /// It also rewrites the change file, so a mod watching the state directory
    /// reads the same change the long poll was woken for. A file that cannot be
    /// written is a warning and nothing else: the wake-up already happened, and no
    /// client's answer depends on the file.
    pub fn publish(&self, seq: u64) {
        self.last.fetch_max(seq, Ordering::SeqCst);
        if let Some(dir) = self.change_dir()
            && let Err(err) = crate::changes::touch(dir, seq).map(|t| {
                self.stamp
                    .store(t.stamp.unwrap_or(t.at_ms), Ordering::SeqCst);
            })
        {
            tracing::warn!(
                %err,
                dir = %dir.display(),
                "could not write the change file a watching mod reads"
            );
        }
        self.notify.notify_waiters();
    }

    /// Moves the hub's sequence back to `seq` and publishes it, for a log that
    /// shrank: a run was closed and a new one began with small sequence numbers.
    /// [`Hub::publish`] keeps the highest, so without this the new run's changes
    /// would never be announced until it passed the old run's sequence (NS16).
    pub fn reset(&self, seq: u64) {
        self.last.store(seq, Ordering::SeqCst);
        self.publish(seq);
    }

    /// Wakes every waiter and rewrites the change file at the current sequence,
    /// for a change the log does not record (a chat line delivered, a transcript
    /// that grew). A client's chat reads on it; the log is untouched.
    pub fn poke(&self) {
        let seq = self.last();
        if let Some(dir) = self.change_dir()
            && let Err(err) = crate::changes::touch(dir, seq).map(|t| {
                self.stamp
                    .store(t.stamp.unwrap_or(t.at_ms), Ordering::SeqCst);
            })
        {
            tracing::warn!(%err, dir = %dir.display(), "could not write the change file a watching mod reads");
        }
        self.notify.notify_waiters();
    }

    /// Like [`Hub::poke`] for an agent's transcript that grew: it wakes the waiters
    /// and moves the change file's `at_ms` and `chat`, but not its `stamp`, so a mod
    /// that re-reads the board or the settings on a moved stamp does not (ND20).
    pub fn poke_transcript(&self) {
        let seq = self.last();
        let chat = self.chat.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(dir) = self.change_dir()
            && let Err(err) =
                crate::changes::touch_transcript(dir, seq, self.stamp.load(Ordering::SeqCst), chat)
        {
            tracing::warn!(%err, dir = %dir.display(), "could not write the change file a watching mod reads");
        }
        self.notify.notify_waiters();
    }

    /// Marks the service as shutting down and wakes every waiter, so a long poll
    /// answers at once instead of holding the shutdown for its whole wait.
    pub fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// Whether [`Hub::close`] was called.
    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    /// The last sequence anyone published through this service.
    pub fn last(&self) -> u64 {
        self.last.load(Ordering::SeqCst)
    }

    /// Resolves on the next publish.
    ///
    /// A publish that lands before a waiter starts waiting is not stored, which
    /// is why every waiter also has a tick: the log is re-checked regardless, so
    /// a missed wake-up costs latency, never an event.
    pub async fn wait(&self) {
        self.notify.notified().await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// NS16: a new run's log starts at a small sequence; the hub follows it down.
    #[test]
    fn reset_moves_the_sequence_back_where_publish_keeps_the_highest() {
        let hub = Hub::new();
        hub.publish(500);
        hub.publish(3);
        assert_eq!(hub.last(), 500, "publish keeps the highest");
        hub.reset(3);
        assert_eq!(hub.last(), 3);
    }

    #[tokio::test]
    async fn publishing_wakes_a_waiter() {
        let hub = Hub::new();
        let waiter = hub.clone();
        let handle = tokio::spawn(async move {
            waiter.wait().await;
            waiter.last()
        });
        // Give the waiter a moment to start waiting before publishing.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        hub.publish(7);
        let seen = handle.await.expect("the waiter finished");
        assert_eq!(seen, 7);
    }

    #[test]
    fn the_counter_never_goes_backwards() {
        let hub = Hub::new();
        hub.publish(5);
        hub.publish(3);
        assert_eq!(hub.last(), 5);
    }

    #[test]
    fn a_hub_with_a_state_directory_touches_the_change_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let hub = Hub::touching(dir.path());
        hub.publish(12);
        let touch = crate::changes::Touch::read(dir.path()).expect("the change file");
        assert_eq!(touch.seq, 12);
    }

    #[test]
    fn a_hub_without_a_state_directory_writes_no_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = dir.path().join("shprd");
        let hub = Hub::new();
        hub.publish(12);
        assert!(!state.exists());
        assert!(crate::changes::Touch::read(&state).is_none());
    }

    #[test]
    fn a_transcript_poke_keeps_the_stamp_even_when_the_file_is_unreadable() {
        let dir = tempfile::tempdir().expect("temp dir");
        let hub = Hub::touching(dir.path());
        hub.publish(5);
        let held = crate::changes::Touch::read(dir.path()).expect("file").stamp;
        std::fs::write(crate::changes::path(dir.path()), "garbage").expect("corrupt");
        std::thread::sleep(std::time::Duration::from_millis(5));
        hub.poke_transcript();
        let after = crate::changes::Touch::read(dir.path()).expect("file");
        assert_eq!(after.stamp, held, "a poke is no settings change");
        assert_eq!(after.chat, Some(1));
    }
}
