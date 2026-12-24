//! A forge that remembers what it was told, and backs off when GitHub says stop.
//!
//! The tick asks the forge about every task pull request and the release pull
//! request every 15 seconds, and the board's snapshot asks the same questions
//! again. GitHub's GraphQL budget is 5,000 points an hour, so the old pattern
//! spent it and stalled every landing until the hourly reset. [`CachingForge`]
//! wraps a real forge and:
//!
//! - keeps each answer for a time that fits what can change: a minute while
//!   checks are pending or nothing is known yet, longer once settled, and a
//!   settled answer about a head is dropped the moment a new head shows;
//! - shares one [`ForgeCache`] per repository ([`shared_cache`]), so the tick's
//!   land step and the snapshot's release card read the same answers;
//! - on a rate-limit error, records it once (a notice naming the reset time),
//!   asks nothing more until the reset, and serves the last answers it has, so
//!   the board keeps its cards.
//!
//! The back-off is also written to `<repo>/.shprd/forge-backoff` (until when, and
//! why), so a hand-run `shprd land` during a back-off reads it and asks nothing,
//! the same as the service.
//!
//! Merging, closing and creating always reach the forge and drop what they make
//! stale.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::forge::{Forge, ForgeError, MergedHeads, Pr, PrLook, PrStatus, is_rate_limited};

/// How long an answer that can still change within the minute is kept.
pub const PENDING_TTL_MS: u64 = 60_000;
/// How long a settled answer (checks finished, mergeable known) is kept.
pub const SETTLED_TTL_MS: u64 = 180_000;
/// How long a merged or closed pull request's answer is kept.
pub const FINAL_TTL_MS: u64 = 600_000;
/// How long to back off when the forge cannot say when its limit resets.
const FALLBACK_BACKOFF_MS: u64 = 15 * 60_000;
/// The longest a back-off may run: the limit resets hourly.
const MAX_BACKOFF_MS: u64 = 65 * 60_000;

/// The clock the cache reads, in milliseconds since the Unix epoch.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// One remembered answer.
#[derive(Debug, Clone)]
struct Entry<T> {
    /// When it was read, in epoch milliseconds.
    at: u64,
    /// How long it holds.
    ttl: u64,
    /// The pull request head it was read at, when that was known.
    head: Option<String>,
    /// The answer.
    value: T,
}

/// Everything the cache remembers.
#[derive(Debug, Default)]
struct Memory {
    /// `find_open` answers by head branch.
    find: BTreeMap<String, Entry<Option<Pr>>>,
    /// `newest` answers by head branch.
    newest: BTreeMap<String, Entry<Option<PrLook>>>,
    /// The listing of merged pull request heads.
    merged: Option<Entry<MergedHeads>>,
    /// `status` answers by pull request number.
    status: BTreeMap<u64, Entry<PrStatus>>,
    /// `mergeable` answers by pull request number.
    mergeable: BTreeMap<u64, Entry<Option<bool>>>,
    /// `failing_checks` answers by pull request number.
    failing: BTreeMap<u64, Entry<Vec<String>>>,
    /// The hash of the body last written to each pull request, by number.
    bodies: BTreeMap<u64, u64>,
    /// No question reaches the forge before this time (epoch milliseconds).
    backoff_until: Option<u64>,
    /// The notice the coordinator has not yet heard.
    notice: Option<String>,
}

/// The remembered answers, shareable between forges of one repository.
#[derive(Debug, Default)]
pub struct ForgeCache {
    /// The memory behind its lock.
    memory: Mutex<Memory>,
    /// Where the back-off is kept for other processes, when there is a state dir.
    backoff_file: Option<PathBuf>,
}

impl ForgeCache {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty cache whose back-off is shared through `file` with every other
    /// process (the service and the CLI) that names the same file.
    pub fn with_backoff_file(file: PathBuf) -> Self {
        Self {
            memory: Mutex::default(),
            backoff_file: Some(file),
        }
    }

    /// The back-off another process (or an earlier run of this one) recorded
    /// that is still in force at `now`: `(until, why)`.
    fn persisted_backoff(&self, now: u64) -> Option<(u64, String)> {
        let text = std::fs::read_to_string(self.backoff_file.as_ref()?).ok()?;
        let (until, why) = text.split_once('\n')?;
        let until: u64 = until.trim().parse().ok()?;
        (until > now).then(|| (until, why.trim().to_string()))
    }

    /// Records a back-off for the other processes. Best effort: a state dir
    /// that cannot be written only costs the sharing.
    fn persist_backoff(&self, until: u64, why: &str) {
        let Some(file) = &self.backoff_file else {
            return;
        };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, format!("{until}\n{why}\n"));
    }

    /// The memory, whatever happened to the thread that last held it.
    fn lock(&self) -> MutexGuard<'_, Memory> {
        self.memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The cache every forge for `repo` shares, made on first use.
pub fn shared_cache(repo: &Path) -> Arc<ForgeCache> {
    static CACHES: OnceLock<Mutex<BTreeMap<PathBuf, Arc<ForgeCache>>>> = OnceLock::new();
    let map = CACHES.get_or_init(Default::default);
    let mut map = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(map.entry(repo.to_path_buf()).or_insert_with(|| {
        Arc::new(ForgeCache::with_backoff_file(
            repo.join(".shprd").join("forge-backoff"),
        ))
    }))
}

/// The wall clock, in epoch milliseconds.
fn system_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A [`Forge`] that answers from memory while memory is fresh.
pub struct CachingForge<F> {
    /// The forge that really answers.
    inner: F,
    /// What has been answered.
    cache: Arc<ForgeCache>,
    /// The time.
    now: Clock,
}

impl<F: Forge> CachingForge<F> {
    /// Wraps `inner`, remembering answers in `cache`.
    pub fn new(inner: F, cache: Arc<ForgeCache>) -> Self {
        Self {
            inner,
            cache,
            now: Arc::new(system_now),
        }
    }

    /// The same forge reading `now` for the time; tests step it by hand.
    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    /// The error a question gets while the forge is backing off.
    fn limited(&self, until: u64) -> ForgeError {
        ForgeError::Failed {
            args: vec![String::from("rate limit")],
            code: None,
            stderr: format!(
                "GitHub's API rate limit is spent; shprd asks nothing more until {}",
                clock_text(until)
            ),
        }
    }

    /// The back-off in force at `now`, if any.
    ///
    /// A back-off another process recorded counts, and is remembered here.
    fn backoff(&self, now: u64) -> Option<u64> {
        let mut memory = self.cache.lock();
        if let Some(until) = memory.backoff_until.filter(|until| *until > now) {
            return Some(until);
        }
        let (until, _) = self.cache.persisted_backoff(now)?;
        memory.backoff_until = Some(until);
        Some(until)
    }

    /// Notes a rate-limit error: backs off until the reset and queues one notice.
    fn enter_backoff(&self, now: u64) {
        let reset_ms = self
            .inner
            .rate_limit_reset()
            .map(|secs| secs.saturating_mul(1000))
            .filter(|reset| *reset > now);
        let until = reset_ms
            .unwrap_or(now + FALLBACK_BACKOFF_MS)
            .min(now + MAX_BACKOFF_MS);
        let already = self.backoff(now).is_some();
        let mut memory = self.cache.lock();
        memory.backoff_until = Some(until);
        self.cache.persist_backoff(
            until,
            "GitHub's API rate limit is spent (shprd backs off until the reset)",
        );
        if !already {
            memory.notice = Some(format!(
                "GitHub's API rate limit is spent, so landings and the release card wait \
                 (the board keeps what it last saw). shprd asks again at {}.",
                clock_text(until)
            ));
        }
    }

    /// Answers from memory while fresh (or while backing off), else asks the
    /// forge and remembers the answer.
    ///
    /// `fetch` returns the answer, how long it holds and the head it was read
    /// at. When the forge says the rate limit is spent, the last answer stands
    /// if there is one.
    fn read<T: Clone>(
        &self,
        lookup: impl Fn(&Memory) -> Option<Entry<T>>,
        fetch: impl FnOnce() -> Result<(T, u64, Option<String>), ForgeError>,
        store: impl FnOnce(&mut Memory, Entry<T>),
    ) -> Result<T, ForgeError> {
        let now = (self.now)();
        let hit = lookup(&self.cache.lock());
        let backoff = self.backoff(now);
        if let Some(entry) = &hit
            && (backoff.is_some() || now.saturating_sub(entry.at) < entry.ttl)
        {
            return Ok(entry.value.clone());
        }
        if let Some(until) = backoff {
            return Err(self.limited(until));
        }
        match fetch() {
            Ok((value, ttl, head)) => {
                let entry = Entry {
                    at: now,
                    ttl,
                    head,
                    value: value.clone(),
                };
                store(&mut self.cache.lock(), entry);
                Ok(value)
            }
            Err(ForgeError::Failed { stderr, .. }) if is_rate_limited(&stderr) => {
                self.enter_backoff(now);
                match hit {
                    Some(entry) => Ok(entry.value),
                    None => Err(self.limited(self.backoff(now).unwrap_or(now))),
                }
            }
            Err(err) => Err(err),
        }
    }

    /// Forgets what is remembered about one pull request: its status, its
    /// mergeability, its failing checks, and the branch lookups that name it.
    /// Other branches' lookups stay.
    fn forget(&self, number: u64) {
        let now = (self.now)();
        let mut memory = self.cache.lock();
        memory
            .find
            .retain(|_, e| e.value.as_ref().is_none_or(|pr| pr.number != number));
        memory.newest.retain(|_, e| {
            e.value
                .as_ref()
                .is_none_or(|look| look.url.rsplit('/').next() != Some(number.to_string().as_str()))
        });
        memory.status.remove(&number);
        memory.mergeable.remove(&number);
        memory.failing.remove(&number);
        memory.bodies.remove(&number);
        // The tables keyed by pull request number were never pruned (C23): an
        // answer older than the longest time it may hold can be shown by
        // nothing, so it goes with the mutation that noticed.
        memory
            .status
            .retain(|_, entry| entry.ttl > 0 && now.saturating_sub(entry.at) < entry.ttl);
        memory
            .mergeable
            .retain(|_, entry| entry.ttl > 0 && now.saturating_sub(entry.at) < entry.ttl);
        memory
            .failing
            .retain(|_, entry| entry.ttl > 0 && now.saturating_sub(entry.at) < entry.ttl);
    }

    /// A mutation never rides on memory: it reaches the forge unless backing off.
    fn write<T>(
        &self,
        forget: impl FnOnce(&Self),
        call: impl FnOnce() -> Result<T, ForgeError>,
    ) -> Result<T, ForgeError> {
        let now = (self.now)();
        if let Some(until) = self.backoff(now) {
            return Err(self.limited(until));
        }
        let result = call();
        if let Err(ForgeError::Failed { stderr, .. }) = &result
            && is_rate_limited(stderr)
        {
            // The mutation never took effect: keep every cached answer.
            self.enter_backoff(now);
            return result;
        }
        forget(self);
        result
    }

    /// The head the cached status of `number` shows, if it is still fresh enough
    /// to trust as the head an answer belongs to.
    fn known_head(&self, number: u64) -> Option<String> {
        self.cache
            .lock()
            .status
            .get(&number)
            .map(|entry| entry.value.head_sha.clone())
    }

    /// Drops `mergeable` and `failing` answers read at a head that is not `head`.
    fn drop_stale_heads(&self, number: u64, head: &str) {
        let mut memory = self.cache.lock();
        if memory
            .mergeable
            .get(&number)
            .is_some_and(|e| e.head.as_deref() != Some(head))
        {
            memory.mergeable.remove(&number);
        }
        if memory
            .failing
            .get(&number)
            .is_some_and(|e| e.head.as_deref() != Some(head))
        {
            memory.failing.remove(&number);
        }
    }
}

/// A moment, in plain words: `HH:MM UTC` of the epoch millisecond `ms`.
fn clock_text(ms: u64) -> String {
    let secs = ms / 1000;
    let minutes = (secs / 60) % 60;
    let hours = (secs / 3600) % 24;
    format!("{hours:02}:{minutes:02} UTC")
}

impl<F: Forge> Forge for CachingForge<F> {
    fn open_base(&self, head: &str) -> Result<Option<String>, ForgeError> {
        // Not cached: a pull request's base can be retargeted on the forge.
        self.inner.open_base(head)
    }

    fn merged_heads(&self) -> Result<MergedHeads, ForgeError> {
        self.read(
            |m| m.merged.clone(),
            || Ok((self.inner.merged_heads()?, FINAL_TTL_MS, None)),
            |m, entry| m.merged = Some(entry),
        )
    }

    fn find_open(&self, head: &str) -> Result<Option<Pr>, ForgeError> {
        self.read(
            |m| m.find.get(head).cloned(),
            || {
                let found = self.inner.find_open(head)?;
                let ttl = if found.is_some() {
                    SETTLED_TTL_MS
                } else {
                    PENDING_TTL_MS
                };
                Ok((found, ttl, None))
            },
            |m, entry| {
                m.find.insert(head.to_string(), entry);
            },
        )
    }

    fn newest(&self, head: &str) -> Result<Option<PrLook>, ForgeError> {
        self.read(
            |m| m.newest.get(head).cloned(),
            || {
                let look = self.inner.newest(head)?;
                let ttl = match &look {
                    Some(look) if !look.open => FINAL_TTL_MS,
                    Some(_) => SETTLED_TTL_MS,
                    None => PENDING_TTL_MS,
                };
                Ok((look, ttl, None))
            },
            |m, entry| {
                m.newest.insert(head.to_string(), entry);
            },
        )
    }

    fn create(
        &self,
        base: &str,
        head: &str,
        title: &str,
        body_file: &Path,
    ) -> Result<Pr, ForgeError> {
        self.write(
            |this| {
                // A new pull request makes this branch's lookups stale, no other's.
                let mut memory = this.cache.lock();
                memory.find.remove(head);
                memory.newest.remove(head);
            },
            || self.inner.create(base, head, title, body_file),
        )
    }

    fn edit_body(&self, number: u64, body_file: &Path) -> Result<(), ForgeError> {
        // A body the pull request already carries is not written again: an edit
        // is a mutation that re-notifies subscribers and counts against GitHub's
        // limit on content-creating requests.
        let hash = std::fs::read(body_file).ok().map(|bytes| {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut hasher);
            hasher.finish()
        });
        if let Some(hash) = hash
            && self.cache.lock().bodies.get(&number) == Some(&hash)
        {
            return Ok(());
        }
        // An edit changes no lookup, so nothing is forgotten.
        let result = self.write(|_| {}, || self.inner.edit_body(number, body_file));
        if let (Ok(()), Some(hash)) = (&result, hash) {
            self.cache.lock().bodies.insert(number, hash);
        }
        result
    }

    fn status(&self, number: u64) -> Result<PrStatus, ForgeError> {
        let status = self.read(
            |m| m.status.get(&number).cloned(),
            || {
                let status = self.inner.status(number)?;
                let ttl = if status.merged {
                    FINAL_TTL_MS
                } else if status.checks_passed.is_none() {
                    PENDING_TTL_MS
                } else {
                    SETTLED_TTL_MS
                };
                let head = Some(status.head_sha.clone());
                Ok((status, ttl, head))
            },
            |m, entry| {
                m.status.insert(number, entry);
            },
        )?;
        self.drop_stale_heads(number, &status.head_sha);
        Ok(status)
    }

    fn merge(&self, number: u64, head_sha: &str) -> Result<(), ForgeError> {
        self.write(
            |this| this.forget(number),
            || self.inner.merge(number, head_sha),
        )
    }

    fn merge_admin(&self, number: u64, head_sha: &str) -> Result<(), ForgeError> {
        self.write(
            |this| this.forget(number),
            || self.inner.merge_admin(number, head_sha),
        )
    }

    fn approve(&self, number: u64) -> Result<crate::forge::Approval, ForgeError> {
        self.write(|this| this.forget(number), || self.inner.approve(number))
    }

    fn mergeable(&self, number: u64) -> Result<Option<bool>, ForgeError> {
        let head = self.known_head(number);
        self.read(
            |m| m.mergeable.get(&number).cloned(),
            || {
                let answer = self.inner.mergeable(number)?;
                let ttl = if answer.is_some() {
                    SETTLED_TTL_MS
                } else {
                    PENDING_TTL_MS
                };
                Ok((answer, ttl, head))
            },
            |m, entry| {
                m.mergeable.insert(number, entry);
            },
        )
    }

    fn failing_checks(&self, number: u64) -> Result<Vec<String>, ForgeError> {
        let head = self.known_head(number);
        let pending = self
            .cache
            .lock()
            .status
            .get(&number)
            .is_none_or(|entry| entry.value.checks_passed.is_none());
        self.read(
            |m| m.failing.get(&number).cloned(),
            || {
                let names = self.inner.failing_checks(number)?;
                let ttl = if pending {
                    PENDING_TTL_MS
                } else {
                    SETTLED_TTL_MS
                };
                Ok((names, ttl, head))
            },
            |m, entry| {
                m.failing.insert(number, entry);
            },
        )
    }

    fn failure_log(&self, number: u64, check: &str) -> Result<String, ForgeError> {
        self.inner.failure_log(number, check)
    }

    fn failure_link(&self, number: u64, check: &str) -> Result<Option<String>, ForgeError> {
        self.inner.failure_link(number, check)
    }

    fn close(&self, number: u64, comment: &str) -> Result<(), ForgeError> {
        self.write(
            |this| this.forget(number),
            || self.inner.close(number, comment),
        )
    }

    fn invalidate(&self, head: &str) {
        let mut memory = self.cache.lock();
        // A push moves the tip, not the branch's pull request: the lookups stay.
        let number = memory
            .find
            .get(head)
            .and_then(|e| e.value.as_ref().map(|pr| pr.number));
        match number {
            Some(number) => {
                memory.status.remove(&number);
                memory.mergeable.remove(&number);
                memory.failing.remove(&number);
            }
            // Not known which pull request the branch has: drop them all.
            None => {
                memory.status.clear();
                memory.mergeable.clear();
                memory.failing.clear();
            }
        }
    }

    fn rate_limit_reset(&self) -> Option<u64> {
        self.inner.rate_limit_reset()
    }

    fn take_notice(&self) -> Option<String> {
        self.cache.lock().notice.take()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// A forge that counts every question and answers from a script.
    struct Counting {
        calls: Mutex<Vec<String>>,
        head: Mutex<String>,
        checks: Mutex<Option<bool>>,
        limited: Mutex<bool>,
        reset: u64,
    }

    impl Counting {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::default(),
                head: Mutex::new("aaa".into()),
                checks: Mutex::new(None),
                limited: Mutex::new(false),
                reset: 0,
            })
        }
        fn count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
        fn log(&self, line: String) -> Result<(), ForgeError> {
            self.calls.lock().unwrap().push(line);
            if *self.limited.lock().unwrap() {
                return Err(ForgeError::Failed {
                    args: vec![],
                    code: Some(1),
                    stderr: "GraphQL: API rate limit already exceeded for user ID 1".into(),
                });
            }
            Ok(())
        }
    }

    impl Forge for Arc<Counting> {
        fn find_open(&self, head: &str) -> Result<Option<Pr>, ForgeError> {
            self.log(format!("find_open {head}"))?;
            Ok(Some(Pr {
                number: head.len() as u64,
                url: String::new(),
                head: head.into(),
            }))
        }
        fn create(&self, _: &str, _: &str, _: &str, _: &Path) -> Result<Pr, ForgeError> {
            unreachable!()
        }
        fn edit_body(&self, number: u64, _: &Path) -> Result<(), ForgeError> {
            self.log(format!("edit_body {number}"))
        }
        fn status(&self, number: u64) -> Result<PrStatus, ForgeError> {
            self.log(format!("status {number}"))?;
            Ok(PrStatus {
                approved: false,
                checks_passed: *self.checks.lock().unwrap(),
                merged: false,
                head_sha: self.head.lock().unwrap().clone(),
                checks_detail: Default::default(),
            })
        }
        fn merge(&self, number: u64, _: &str) -> Result<(), ForgeError> {
            self.log(format!("merge {number}"))
        }
        fn mergeable(&self, number: u64) -> Result<Option<bool>, ForgeError> {
            self.log(format!("mergeable {number}"))?;
            Ok(Some(true))
        }
        fn failing_checks(&self, number: u64) -> Result<Vec<String>, ForgeError> {
            self.log(format!("failing_checks {number}"))?;
            Ok(vec![])
        }
        fn newest(&self, head: &str) -> Result<Option<PrLook>, ForgeError> {
            self.log(format!("newest {head}"))?;
            Ok(Some(PrLook {
                url: String::new(),
                open: true,
            }))
        }
        fn rate_limit_reset(&self) -> Option<u64> {
            (self.reset > 0).then_some(self.reset)
        }
    }

    fn clocked(inner: &Arc<Counting>, start: u64) -> (CachingForge<Arc<Counting>>, Arc<AtomicU64>) {
        let time = Arc::new(AtomicU64::new(start));
        let t = Arc::clone(&time);
        let forge = CachingForge::new(Arc::clone(inner), Arc::new(ForgeCache::new()))
            .with_clock(Arc::new(move || t.load(Ordering::SeqCst)));
        (forge, time)
    }

    #[test]
    fn an_unchanged_body_is_not_written_again_and_keeps_every_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let body = dir.path().join("body.md");
        std::fs::write(&body, "one").unwrap();
        let inner = Counting::new();
        let (forge, _time) = clocked(&inner, 1_000_000);
        forge.find_open("a").unwrap();
        forge.find_open("bb").unwrap();
        forge.edit_body(1, &body).unwrap();
        forge.edit_body(1, &body).unwrap();
        let edits = |n: &Counting| {
            n.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.starts_with("edit_body"))
                .count()
        };
        assert_eq!(edits(&inner), 1, "the same body is written once");
        forge.find_open("a").unwrap();
        forge.find_open("bb").unwrap();
        assert_eq!(inner.count(), 3, "a body edit forgets no lookup");
        std::fs::write(&body, "two").unwrap();
        forge.edit_body(1, &body).unwrap();
        assert_eq!(edits(&inner), 2, "a changed body is written");
    }

    #[test]
    fn a_push_drops_the_cached_status_of_that_branch_only() {
        let inner = Counting::new();
        *inner.checks.lock().unwrap() = Some(true);
        let (forge, _time) = clocked(&inner, 1_000_000);
        let pr = forge.find_open("a").unwrap().unwrap();
        let other = forge.find_open("bb").unwrap().unwrap();
        forge.status(pr.number).unwrap();
        forge.status(other.number).unwrap();
        let before = inner.count();
        forge.invalidate("a");
        forge.status(other.number).unwrap();
        assert_eq!(inner.count(), before, "the other branch's status stays");
        forge.status(pr.number).unwrap();
        assert_eq!(
            inner.count(),
            before + 1,
            "the pushed branch is asked again"
        );
        let after = inner.count();
        forge.find_open("a").unwrap();
        assert_eq!(inner.count(), after, "a push keeps the branch lookup");
    }

    #[test]
    fn an_unchanged_head_costs_no_second_call_within_the_interval() {
        let inner = Counting::new();
        let (forge, time) = clocked(&inner, 1_000_000);
        forge.status(7).unwrap();
        forge.mergeable(7).unwrap();
        let first = inner.count();
        for _ in 0..3 {
            time.fetch_add(15_000, Ordering::SeqCst);
            forge.status(7).unwrap();
            forge.mergeable(7).unwrap();
        }
        assert_eq!(inner.count(), first, "answers within the interval are kept");
        // Checks are pending: the minute is up, so it asks again.
        time.fetch_add(20_000, Ordering::SeqCst);
        forge.status(7).unwrap();
        assert_eq!(inner.count(), first + 1);
    }

    #[test]
    fn a_settled_answer_is_kept_longer_than_a_pending_one() {
        let inner = Counting::new();
        *inner.checks.lock().unwrap() = Some(true);
        let (forge, time) = clocked(&inner, 1_000_000);
        forge.status(7).unwrap();
        time.fetch_add(120_000, Ordering::SeqCst);
        forge.status(7).unwrap();
        assert_eq!(inner.count(), 1);
        time.fetch_add(70_000, Ordering::SeqCst);
        forge.status(7).unwrap();
        assert_eq!(inner.count(), 2);
    }

    #[test]
    fn a_new_head_asks_again_about_what_it_changes() {
        let inner = Counting::new();
        *inner.checks.lock().unwrap() = Some(true);
        let (forge, time) = clocked(&inner, 1_000_000);
        forge.status(7).unwrap();
        forge.mergeable(7).unwrap();
        *inner.head.lock().unwrap() = "bbb".into();
        time.fetch_add(181_000, Ordering::SeqCst);
        forge.status(7).unwrap();
        forge.mergeable(7).unwrap();
        let calls = inner.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            ["status 7", "mergeable 7", "status 7", "mergeable 7"]
        );
    }

    #[test]
    fn a_merge_drops_what_it_made_stale() {
        let inner = Counting::new();
        let (forge, _) = clocked(&inner, 1_000_000);
        forge.status(7).unwrap();
        forge.merge(7, "aaa").unwrap();
        forge.status(7).unwrap();
        assert_eq!(inner.count(), 3);
    }

    #[test]
    fn a_rate_limited_mutation_keeps_cached_lookups() {
        let inner = Counting::new();
        let (forge, _) = clocked(&inner, 1_000_000);
        let found = forge.find_open("x").unwrap();
        forge.status(7).unwrap();
        *inner.limited.lock().unwrap() = true;
        assert!(forge.merge(7, "aaa").is_err());
        let before = inner.count();
        assert_eq!(forge.find_open("x").unwrap(), found);
        assert!(forge.status(7).is_ok());
        assert_eq!(inner.count(), before, "answers came from memory");
    }

    #[test]
    fn a_back_off_is_shared_with_another_process_through_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("forge-backoff");
        let make = |inner: &Arc<Counting>| {
            CachingForge::new(
                Arc::clone(inner),
                Arc::new(ForgeCache::with_backoff_file(file.clone())),
            )
            .with_clock(Arc::new(|| 1_000_000))
        };
        let first = Arc::new(Counting {
            reset: 1_000 + 1_800,
            ..Arc::try_unwrap(Counting::new()).ok().unwrap()
        });
        *first.limited.lock().unwrap() = true;
        let _ = make(&first).find_open("a");
        assert!(file.exists(), "the deadline is written down");
        // A second process, with its own empty memory, asks nothing.
        let second = Counting::new();
        assert!(make(&second).find_open("a").is_err());
        assert_eq!(second.count(), 0, "the other process backs off too");
    }

    #[test]
    fn a_rate_limit_is_noticed_once_backs_off_and_keeps_the_last_answers() {
        let inner = Arc::new(Counting {
            reset: 1_000 + 1_800,
            ..Arc::try_unwrap(Counting::new()).ok().unwrap()
        });
        let (forge, time) = clocked(&inner, 1_000_000);
        let known = forge.status(7).unwrap();
        assert!(forge.take_notice().is_none());
        // The limit is spent; the entry has expired, so the forge is asked.
        *inner.limited.lock().unwrap() = true;
        time.fetch_add(61_000, Ordering::SeqCst);
        let before = inner.count();
        assert_eq!(forge.status(7).unwrap(), known, "the last answer stands");
        assert_eq!(inner.count(), before + 1);
        let notice = forge.take_notice().expect("one notice");
        assert!(
            notice.contains("rate limit") && notice.contains("00:46 UTC"),
            "{notice}"
        );
        // Backing off: nothing more reaches the forge, nothing new is told.
        for _ in 0..10 {
            time.fetch_add(15_000, Ordering::SeqCst);
            assert_eq!(forge.status(7).unwrap(), known);
            assert!(forge.find_open("x").is_err(), "unknown questions say why");
            assert!(forge.merge(7, "aaa").is_err());
        }
        assert_eq!(inner.count(), before + 1);
        assert!(forge.take_notice().is_none());
        // After the reset the forge is asked again.
        *inner.limited.lock().unwrap() = false;
        time.store((1_000 + 1_800) * 1000 + 1, Ordering::SeqCst);
        assert!(forge.find_open("x").is_ok());
    }

    #[test]
    fn a_back_off_is_shared_with_another_process_through_the_state_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join(".shprd").join("forge-backoff");
        let inner = Arc::new(Counting {
            reset: 1_000 + 1_800,
            ..Arc::try_unwrap(Counting::new()).ok().unwrap()
        });
        *inner.limited.lock().unwrap() = true;
        let time = Arc::new(AtomicU64::new(1_000_000));
        let clock = |t: &Arc<AtomicU64>| {
            let t = Arc::clone(t);
            Arc::new(move || t.load(Ordering::SeqCst)) as Clock
        };
        // The service hits the limit and records the back-off.
        let service = CachingForge::new(
            Arc::clone(&inner),
            Arc::new(ForgeCache::with_backoff_file(file.clone())),
        )
        .with_clock(clock(&time));
        assert!(service.status(7).is_err());
        assert_eq!(inner.count(), 1);
        let kept = std::fs::read_to_string(&file).unwrap();
        assert!(
            kept.starts_with("2800000\n") && kept.contains("rate limit"),
            "{kept}"
        );
        // A hand-run CLI (its own, empty cache) asks nothing during the back-off.
        let other = Counting::new();
        let cli = CachingForge::new(
            Arc::clone(&other),
            Arc::new(ForgeCache::with_backoff_file(file.clone())),
        )
        .with_clock(clock(&time));
        assert!(cli.status(7).is_err());
        assert!(cli.merge(7, "aaa").is_err());
        assert_eq!(other.count(), 0, "the CLI never reached GitHub");
        // After the reset it asks again.
        time.store(2_800_001, Ordering::SeqCst);
        assert!(cli.status(7).is_ok());
        assert_eq!(other.count(), 1);
    }

    /// Replays one minute of the live board — a tick every 15 s over 3 task pull
    /// requests (land step: `find_open` + `status`) and the release pull request
    /// (the pass's judge plus the snapshot's card) — and counts trait calls.
    fn minute(forge: &dyn Forge) {
        for task in ["a", "bb", "ccc"] {
            if let Some(pr) = forge.find_open(task).unwrap() {
                forge.status(pr.number).unwrap();
            }
        }
        // The tick's release pass.
        let pr = forge.find_open("release").unwrap().unwrap();
        forge.mergeable(pr.number).unwrap();
        forge.status(pr.number).unwrap();
        forge.failing_checks(pr.number).unwrap();
        // The snapshot's card: newest, find_open, judge, head check.
        forge.newest("release").unwrap();
        forge.find_open("release").unwrap();
        forge.mergeable(pr.number).unwrap();
        forge.status(pr.number).unwrap();
        forge.find_open("release").unwrap();
        forge.status(pr.number).unwrap();
    }

    #[test]
    fn calls_per_minute_with_three_task_prs_and_a_release_pr() {
        let bare = Counting::new();
        for _ in 0..4 {
            minute(&bare);
        }
        let before = bare.count();
        let inner = Counting::new();
        *inner.checks.lock().unwrap() = Some(true);
        let (forge, time) = clocked(&inner, 1_000_000);
        // Ten settled minutes, then the per-minute average.
        for _ in 0..40 {
            time.fetch_add(15_000, Ordering::SeqCst);
            minute(&forge);
        }
        let after = inner.count() as f64 / 10.0;
        println!("trait calls per minute: before {before}, after {after}");
        assert!(after * 4.0 <= before as f64, "{after} vs {before}");
    }
}
