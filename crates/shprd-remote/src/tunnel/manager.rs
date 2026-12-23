//! The tunnel manager: one tunnel at a time, behind the password rule.
//!
//! It is the only code that starts a tunnel, and it holds every rule M7d §4.3
//! gives the lifecycle in one place, so the CLI, the HTTP routes and a test all
//! get them whichever door they came in by:
//!
//! * **fail closed** — a provider on the public internet does not start unless a
//!   login password is set, and a password file that cannot be read counts as
//!   none (there is no `--force`, and nothing here takes a flag that bypasses
//!   it). The check runs before anything is spawned, and again once the tunnel
//!   is up, because the password may have been cleared while it started;
//! * **one at a time** — a second start is refused, not queued;
//! * **the allowlist follows the tunnel** — the endpoint's host is added to the
//!   `Host` allowlist when the tunnel comes up and removed when it goes down,
//!   however it goes down;
//! * **a storm pauses it** — a supervisor stops serving when the sign-in limits
//!   that mean "someone is guessing" trip ([`StormSignal`]), and resumes when the
//!   block the person was given ends; only the tunnel's own process dying ends
//!   the tunnel. Tearing the tunnel down on a guesser's word would be a lever an
//!   anonymous visitor pulls to lock the owner out;
//! * **its record is truthful** — `web.json` says on only while a tunnel is.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use shprd_core::log::Clock;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use super::parse::mask_url;
use super::state::{WebFile, qr_svg};
use super::{Edge, Options, Provider, Tunnel, TunnelError, TunnelFactory, TunnelState};
use crate::hosts::AllowedHosts;
use crate::limits::StormSignal;
use crate::password::PasswordStore;

/// How often the supervisor looks at the tunnel and the storm signal.
const POLL: Duration = Duration::from_secs(1);

/// How long a storm pauses the tunnel: one account-or-global block, which is
/// the longest the limiter gives before a guesser is refused anyway.
const PAUSED_FOR: Duration = Duration::from_secs(15 * 60);

/// What `web.json` says while a storm pauses the tunnel.
const PAUSED_STORM: &str =
    "sign-ins paused after a burst of wrong passwords; the tunnel resumes on its own";

/// What `web up` asks for.
#[derive(Debug, Clone)]
pub struct StartRequest {
    /// Which provider.
    pub provider: Provider,
    /// The settings that shape it.
    pub options: Options,
}

/// What the manager holds while a tunnel is up.
struct Slot {
    /// The running tunnel.
    tunnel: Option<Box<dyn Tunnel>>,
    /// The host it added to the allowlist.
    host: Option<String>,
    /// The supervisor watching it.
    supervisor: Option<JoinHandle<()>>,
    /// Which tunnel the supervisor belongs to: a supervisor that finds a newer
    /// generation than its own does nothing.
    generation: u64,
}

/// What a status call reads without waiting for a start that is in progress.
#[derive(Default)]
struct View {
    file: WebFile,
    edge: Option<Edge>,
    starting: bool,
}

struct Inner {
    state_dir: PathBuf,
    hosts: AllowedHosts,
    password: PasswordStore,
    storm: StormSignal,
    clock: Arc<dyn Clock + Send + Sync>,
    factory: Arc<dyn TunnelFactory>,
    poll: Duration,
    /// How long a storm pauses serving (see [`supervise`]).
    pause: Duration,
    slot: Mutex<Slot>,
    view: RwLock<View>,
}

/// Starts, watches and stops the one tunnel.
#[derive(Clone)]
pub struct TunnelManager {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for TunnelManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TunnelManager")
    }
}

impl TunnelManager {
    /// A manager over `gateway`'s allowlist, password and storm signal, writing
    /// `web.json` in `state_dir`, building tunnels with `factory`.
    pub fn new(
        state_dir: &std::path::Path,
        gateway: &crate::Gateway,
        clock: Arc<dyn Clock + Send + Sync>,
        factory: Arc<dyn TunnelFactory>,
    ) -> Self {
        Self::with_poll(state_dir, gateway, clock, factory, POLL)
    }

    /// [`TunnelManager::new`] with another supervisor interval, so a test does
    /// not wait a second per look.
    pub fn with_poll(
        state_dir: &std::path::Path,
        gateway: &crate::Gateway,
        clock: Arc<dyn Clock + Send + Sync>,
        factory: Arc<dyn TunnelFactory>,
        poll: Duration,
    ) -> Self {
        Self::with_poll_and_pause(state_dir, gateway, clock, factory, poll, PAUSED_FOR)
    }

    /// [`TunnelManager::with_poll`] with another storm pause as well, so a test
    /// does not wait a quarter of an hour for the tunnel to answer again.
    pub fn with_poll_and_pause(
        state_dir: &std::path::Path,
        gateway: &crate::Gateway,
        clock: Arc<dyn Clock + Send + Sync>,
        factory: Arc<dyn TunnelFactory>,
        poll: Duration,
        pause: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                state_dir: state_dir.to_path_buf(),
                hosts: gateway.hosts(),
                password: gateway.password().clone(),
                storm: gateway.storm(),
                clock,
                factory,
                poll,
                pause,
                slot: Mutex::new(Slot {
                    tunnel: None,
                    host: None,
                    supervisor: None,
                    generation: 0,
                }),
                view: RwLock::new(View::default()),
            }),
        }
    }

    /// Forgets what a service that did not stop cleanly left in `web.json`.
    ///
    /// A new service has no tunnel, whatever the file says; leaving "on" there
    /// would show a link that goes nowhere.
    pub fn reset(&self) {
        // A tunnel process the dead service left behind is ended first.
        super::process::reap_leftover_child(&self.inner.state_dir);
        let was = WebFile::read(&self.inner.state_dir);
        let why = was
            .on
            .then(|| "the service restarted, so its tunnel ended".to_owned());
        self.inner.record_off(why);
    }

    /// The record, as `web.json` would hold it right now.
    pub fn file(&self) -> WebFile {
        self.inner.view().file.clone()
    }

    /// The endpoint the gate's side needs, while a tunnel is up.
    pub fn edge(&self) -> Option<Edge> {
        self.inner.view().edge.clone()
    }

    /// Whether a tunnel is being started.
    pub fn starting(&self) -> bool {
        self.inner.view().starting
    }

    /// Starts the tunnel to `local`, or says why it did not.
    ///
    /// Every refusal is a [`TunnelError`] whose words carry no address, and every
    /// refusal leaves `web.json` saying off, with the reason.
    pub async fn start(
        &self,
        request: StartRequest,
        local: SocketAddr,
    ) -> Result<WebFile, TunnelError> {
        let inner = &self.inner;
        let mut slot = inner
            .slot
            .try_lock()
            .map_err(|_| TunnelError::Busy("starting or stopping"))?;
        if slot.tunnel.is_some() {
            return Err(TunnelError::Busy("up"));
        }
        // Fail closed before anything is looked for or spawned. The refusal is
        // recorded, so the remote box can show why there is no tunnel.
        if request.provider.needs_password() {
            inner
                .require_password()
                .inspect_err(|err| inner.record_off(Some(err.to_string())))?;
        }
        let mut tunnel = inner
            .factory
            .create(request.provider, &request.options)
            .inspect_err(|err| inner.record_off(Some(err.to_string())))?;
        // The tunnel's own claim is checked too: a provider that says it is
        // public is held to the rule whatever the table above said about it.
        if tunnel.needs_password() {
            inner
                .require_password()
                .inspect_err(|err| inner.record_off(Some(err.to_string())))?;
        }

        inner.set_starting(true);
        let version = tunnel.version().await;
        tracing::info!(
            provider = request.provider.word(),
            version = version.as_deref().unwrap_or("unknown"),
            "starting a tunnel"
        );
        let started = tunnel.start(local).await;
        inner.set_starting(false);
        let endpoint = match started {
            Ok(endpoint) => endpoint,
            Err(err) => {
                let _ = tunnel.stop().await;
                inner.record_off(Some(err.to_string()));
                return Err(err);
            }
        };

        // The password may have been cleared while the tunnel came up; a public
        // address with no password behind it must not survive that.
        if (endpoint.public_internet || request.provider.needs_password())
            && let Err(err) = inner.require_password()
        {
            let _ = tunnel.stop().await;
            inner.record_off(Some(err.to_string()));
            return Err(err);
        }
        if let Err(err) = inner.hosts.add(&endpoint.host) {
            let _ = tunnel.stop().await;
            let err = TunnelError::Failed(format!("the tunnel's host cannot be allowed: {err}"));
            inner.record_off(Some(err.to_string()));
            return Err(err);
        }
        let file = WebFile {
            on: true,
            provider: Some(request.provider.word().to_owned()),
            link: Some(endpoint.url().to_owned()),
            qr_svg: qr_svg(endpoint.url()),
            why: None,
            at: inner.now(),
            version,
        };
        if let Err(err) = file.write(&inner.state_dir) {
            inner.hosts.remove(&endpoint.host);
            let _ = tunnel.stop().await;
            let err = TunnelError::Failed(format!("could not write web.json: {err}"));
            inner.record_off(Some(err.to_string()));
            return Err(err);
        }
        tracing::info!(
            provider = request.provider.word(),
            link = %mask_url(endpoint.url()),
            public_internet = endpoint.public_internet,
            "the tunnel is up"
        );

        if let Some((pid, program)) = tunnel.child() {
            super::process::remember_child(&inner.state_dir, pid, &program);
        }
        slot.generation += 1;
        let generation = slot.generation;
        slot.host = Some(endpoint.host.clone());
        slot.tunnel = Some(tunnel);
        slot.supervisor = Some(tokio::spawn(supervise(
            inner.clone(),
            generation,
            inner.storm.count(),
        )));
        {
            let mut view = inner.view_mut();
            view.file = file.clone();
            view.edge = Some(Edge {
                provider: request.provider,
                host: endpoint.host,
            });
        }
        Ok(file)
    }

    /// Stops the tunnel, removes its host from the allowlist and records why.
    ///
    /// Stopping when nothing is up is not an error. A provider that fails to
    /// stop cleanly (Tailscale's `serve off`) still has its host removed and
    /// its record written, and the error is returned after.
    pub async fn stop(&self, why: Option<&str>) -> Result<WebFile, TunnelError> {
        let mut slot = self.inner.slot.lock().await;
        self.inner
            .end(&mut slot, why.map(str::to_owned), false)
            .await?;
        Ok(self.file())
    }

    /// Stops the tunnel on the service's way out. Errors are logged, not
    /// returned: there is nothing left to tell.
    pub async fn shutdown(&self) {
        if let Err(err) = self.stop(None).await {
            tracing::warn!(%err, "the tunnel did not stop cleanly");
        }
    }
}

impl Inner {
    fn view(&self) -> std::sync::RwLockReadGuard<'_, View> {
        match self.view.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn view_mut(&self) -> std::sync::RwLockWriteGuard<'_, View> {
        match self.view.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn set_starting(&self, starting: bool) {
        self.view_mut().starting = starting;
    }

    fn now(&self) -> u64 {
        self.clock.now_ms() / 1000
    }

    /// Refuses unless a password is set. A file that cannot be read is not
    /// "set": the reason says so, because the person has to fix it.
    fn require_password(&self) -> Result<(), TunnelError> {
        match self.password.is_set() {
            Ok(true) => Ok(()),
            Ok(false) => Err(TunnelError::NeedsPassword(
                "this address can be reached by others (the whole internet, or everyone on \
                 your network), and no login password is set: run `shprd web password set` \
                 first (there is no way around this)"
                    .to_owned(),
            )),
            Err(_) => Err(TunnelError::NeedsPassword(
                "this address can be reached by others (the whole internet, or everyone on \
                 your network), and the login password could not be read, which counts as \
                 none: run `shprd web password set` to set it again"
                    .to_owned(),
            )),
        }
    }

    /// Writes the record while the tunnel stays up but stops answering sign-ins.
    fn record_paused(&self, why: Option<String>) {
        let mut file = self.view().file.clone();
        file.why = why;
        if let Err(err) = file.write(&self.state_dir) {
            tracing::warn!(%err, "could not write web.json");
        }
        self.view_mut().file = file;
    }

    /// Writes the serving record again, once a pause is over.
    fn record_serving(&self, slot: &Slot) {
        let mut file = self.view().file.clone();
        file.why = None;
        // The tunnel is still in the slot; only a shutdown takes it away.
        if slot.tunnel.is_none() {
            file.on = false;
        }
        if let Err(err) = file.write(&self.state_dir) {
            tracing::warn!(%err, "could not write web.json");
        }
        self.view_mut().file = file;
    }

    /// Writes the off record, with `why`, and clears the view.
    fn record_off(&self, why: Option<String>) {
        let file = WebFile {
            on: false,
            why,
            at: self.now(),
            ..WebFile::default()
        };
        if let Err(err) = file.write(&self.state_dir) {
            tracing::warn!(%err, "could not write web.json");
        }
        let mut view = self.view_mut();
        view.file = file;
        view.edge = None;
    }

    /// Ends the tunnel in `slot`. `own` is true when the caller is the
    /// supervisor itself, which must not abort its own task.
    async fn end(
        &self,
        slot: &mut Slot,
        why: Option<String>,
        own: bool,
    ) -> Result<(), TunnelError> {
        if let Some(handle) = slot.supervisor.take()
            && !own
        {
            handle.abort();
        }
        slot.generation += 1;
        let stopped = match slot.tunnel.take() {
            Some(mut tunnel) => tunnel.stop().await,
            None => Ok(()),
        };
        super::process::forget_child(&self.state_dir);
        if let Some(host) = slot.host.take() {
            self.hosts.remove(&host);
        }
        let why = match (&stopped, why) {
            (Err(err), _) => Some(err.to_string()),
            (Ok(()), why) => why,
        };
        self.record_off(why);
        stopped
    }
}

/// Watches one tunnel until it ends, and pauses serving while it must.
///
/// A storm is a burst of wrong passwords, which is a reason to stop answering
/// the password: tearing the tunnel down would hand any anonymous visitor the
/// lever the finding names (S36), because a visitor who guessed wrongly could
/// end the owner's tunnel and, with no way back in, lock them out. The tunnel
/// therefore stays up, says so in `web.json`, and resumes on its own once the
/// longest block the limiter gives is over.
async fn supervise(inner: Arc<Inner>, generation: u64, mut baseline: u64) {
    // When the pause ends. Kept here and not in a sleep under the slot lock: a
    // stop, a start and the service's shutdown all take that lock, and none of
    // them may wait out a storm (NS6).
    let mut paused_until: Option<tokio::time::Instant> = None;
    loop {
        tokio::time::sleep(inner.poll).await;
        let mut slot = inner.slot.lock().await;
        if slot.generation != generation {
            return;
        }
        match paused_until {
            Some(until) if tokio::time::Instant::now() >= until => {
                tracing::warn!("the pause is over: the tunnel answers again");
                inner.record_serving(&slot);
                baseline = inner.storm.count();
                paused_until = None;
            }
            Some(_) => {}
            None if inner.storm.count() > baseline => {
                tracing::warn!("a burst of failed sign-ins: pausing the tunnel");
                inner.record_paused(Some(PAUSED_STORM.to_owned()));
                paused_until = Some(tokio::time::Instant::now() + inner.pause);
            }
            None => {}
        }
        let Some(tunnel) = slot.tunnel.as_mut() else {
            return;
        };
        if let TunnelState::Failed { why } = tunnel.status().await {
            tracing::warn!("the tunnel ended on its own");
            let _ = inner.end(&mut slot, Some(why), true).await;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use shprd_core::log::SystemClock;

    use super::*;
    use crate::tunnel::{BoxFuture, PublicEndpoint};

    /// What the fake tunnels were asked, shared with the test.
    #[derive(Default)]
    struct Log {
        created: AtomicUsize,
        started: AtomicUsize,
        stopped: AtomicUsize,
        /// What the next tunnel's `status` answers.
        dead: StdMutex<Option<String>>,
        /// Run just before the tunnel reports its address.
        during_start: StdMutex<Option<Box<dyn Fn() + Send>>>,
        /// The name the next tunnel is reached at.
        host: StdMutex<String>,
    }

    impl std::fmt::Debug for Log {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Log")
        }
    }

    struct Fake {
        provider: Provider,
        log: Arc<Log>,
        claims_public: bool,
    }

    impl Tunnel for Fake {
        fn provider(&self) -> Provider {
            self.provider
        }
        fn public_internet(&self) -> bool {
            self.claims_public
        }
        fn version(&self) -> BoxFuture<'_, Option<String>> {
            Box::pin(async { Some("fake 1.0".to_owned()) })
        }
        fn start(
            &mut self,
            _local: SocketAddr,
        ) -> BoxFuture<'_, Result<PublicEndpoint, TunnelError>> {
            Box::pin(async move {
                self.log.started.fetch_add(1, Ordering::SeqCst);
                if let Some(hook) = self.log.during_start.lock().unwrap().take() {
                    hook();
                }
                let host = self.log.host.lock().unwrap().clone();
                Ok(PublicEndpoint::new(&format!("https://{host}"), self.provider).unwrap())
            })
        }
        fn status(&mut self) -> BoxFuture<'_, TunnelState> {
            Box::pin(async move {
                match self.log.dead.lock().unwrap().clone() {
                    Some(why) => TunnelState::Failed { why },
                    None => TunnelState::Starting,
                }
            })
        }
        fn stop(&mut self) -> BoxFuture<'_, Result<(), TunnelError>> {
            Box::pin(async move {
                self.log.stopped.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
    }

    #[derive(Debug)]
    struct FakeFactory {
        log: Arc<Log>,
        /// Whether every tunnel claims to be public whatever its provider says.
        claims_public: bool,
    }

    impl TunnelFactory for FakeFactory {
        fn create(
            &self,
            provider: Provider,
            _options: &Options,
        ) -> Result<Box<dyn Tunnel>, TunnelError> {
            self.log.created.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Fake {
                provider,
                log: self.log.clone(),
                claims_public: self.claims_public || provider.public_internet(),
            }))
        }
    }

    struct Rig {
        dir: tempfile::TempDir,
        gateway: crate::Gateway,
        manager: TunnelManager,
        log: Arc<Log>,
    }

    fn rig_with(claims_public: bool) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock + Send + Sync> = Arc::new(SystemClock);
        let gateway = crate::Gateway::new(dir.path(), clock.clone());
        let log = Arc::new(Log::default());
        *log.host.lock().unwrap() = "first-name.trycloudflare.com".to_owned();
        let factory = Arc::new(FakeFactory {
            log: log.clone(),
            claims_public,
        });
        let manager = TunnelManager::with_poll(
            dir.path(),
            &gateway,
            clock,
            factory,
            Duration::from_millis(20),
        );
        Rig {
            dir,
            gateway,
            manager,
            log,
        }
    }

    fn rig() -> Rig {
        rig_with(false)
    }

    /// A rig whose storm pause is `pause`, so a test does not wait a quarter of
    /// an hour for the tunnel to answer again.
    fn rig_pausing(pause: Duration) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock + Send + Sync> = Arc::new(SystemClock);
        let gateway = crate::Gateway::new(dir.path(), clock.clone());
        let log = Arc::new(Log::default());
        *log.host.lock().unwrap() = "first-name.trycloudflare.com".to_owned();
        let factory = Arc::new(FakeFactory {
            log: log.clone(),
            claims_public: false,
        });
        let manager = TunnelManager::with_poll_and_pause(
            dir.path(),
            &gateway,
            clock,
            factory,
            Duration::from_millis(20),
            pause,
        );
        Rig {
            dir,
            gateway,
            manager,
            log,
        }
    }

    fn set_password(rig: &Rig) {
        rig.gateway
            .password()
            .set_with_cost("correct horse battery staple", 8, 1, 1)
            .unwrap();
    }

    fn request(provider: Provider) -> StartRequest {
        StartRequest {
            provider,
            options: Options::default(),
        }
    }

    fn local() -> SocketAddr {
        "127.0.0.1:18080".parse().unwrap()
    }

    async fn until(mut condition: impl FnMut() -> bool) {
        for _ in 0..200 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the condition never held");
    }

    #[tokio::test]
    async fn a_tunnel_others_can_reach_does_not_start_without_a_password() {
        let rig = rig();
        for provider in [
            Provider::CloudflaredQuick,
            Provider::Local,
            Provider::Ngrok,
            Provider::Tunnl,
        ] {
            let err = rig
                .manager
                .start(request(provider), local())
                .await
                .unwrap_err();
            assert!(
                matches!(err, TunnelError::NeedsPassword(_)),
                "{provider:?}: {err}"
            );
        }
        // Nothing was even built, let alone run, and nothing was allowed.
        assert_eq!(rig.log.created.load(Ordering::SeqCst), 0);
        assert_eq!(rig.log.started.load(Ordering::SeqCst), 0);
        assert!(rig.gateway.hosts().list().is_empty());
        let file = WebFile::read(rig.dir.path());
        assert!(!file.on);
        assert!(
            file.why
                .unwrap_or_default()
                .contains("no login password is set")
        );
    }

    #[tokio::test]
    async fn an_unreadable_password_file_counts_as_no_password() {
        let rig = rig();
        std::fs::write(rig.gateway.password().path(), "{ this is not json").unwrap();
        let err = rig
            .manager
            .start(request(Provider::Tunnl), local())
            .await
            .unwrap_err();
        assert!(matches!(err, TunnelError::NeedsPassword(_)), "{err}");
        assert!(err.to_string().contains("could not be read"), "{err}");
        assert_eq!(rig.log.created.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn tailscale_may_run_without_a_password() {
        let rig = rig();
        *rig.log.host.lock().unwrap() = "studio.tail1234.ts.net".to_owned();
        let file = rig
            .manager
            .start(request(Provider::Tailscale), local())
            .await
            .unwrap();
        assert!(file.on);
        assert_eq!(rig.gateway.hosts().list(), ["studio.tail1234.ts.net"]);
        rig.manager.stop(None).await.unwrap();
    }

    #[tokio::test]
    async fn a_tunnel_that_claims_to_be_public_is_held_to_the_rule_whatever_its_provider() {
        let rig = rig_with(true);
        let err = rig
            .manager
            .start(request(Provider::Tailscale), local())
            .await
            .unwrap_err();
        assert!(matches!(err, TunnelError::NeedsPassword(_)), "{err}");
        assert_eq!(rig.log.started.load(Ordering::SeqCst), 0, "nothing ran");
    }

    #[tokio::test]
    async fn start_allows_the_host_and_writes_a_private_record_and_stop_undoes_both() {
        use std::os::unix::fs::PermissionsExt;
        let rig = rig();
        set_password(&rig);
        let file = rig
            .manager
            .start(request(Provider::CloudflaredQuick), local())
            .await
            .unwrap();
        assert!(file.on);
        assert_eq!(file.provider.as_deref(), Some("cloudflared"));
        assert_eq!(
            file.link.as_deref(),
            Some("https://first-name.trycloudflare.com")
        );
        assert!(file.qr_svg.as_deref().unwrap_or("").contains("<svg"));
        assert_eq!(file.version.as_deref(), Some("fake 1.0"));
        assert_eq!(rig.gateway.hosts().list(), ["first-name.trycloudflare.com"]);
        assert!(
            rig.gateway
                .host_allowed(Some("first-name.trycloudflare.com"))
        );
        assert!(!rig.gateway.host_allowed(Some("other.trycloudflare.com")));
        assert_eq!(WebFile::read(rig.dir.path()), file);
        let mode = std::fs::metadata(WebFile::path(rig.dir.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(
            rig.manager.edge().map(|edge| edge.host),
            Some("first-name.trycloudflare.com".to_owned())
        );

        let stopped = rig.manager.stop(Some("web down")).await.unwrap();
        assert!(!stopped.on);
        assert!(rig.gateway.hosts().list().is_empty());
        assert!(
            !rig.gateway
                .host_allowed(Some("first-name.trycloudflare.com"))
        );
        assert_eq!(rig.log.stopped.load(Ordering::SeqCst), 1);
        let after = WebFile::read(rig.dir.path());
        assert!(!after.on);
        assert_eq!(after.link, None, "the off record keeps no address");
        assert_eq!(after.why.as_deref(), Some("web down"));
        assert!(rig.manager.edge().is_none());
        // A second stop is not an error and stops nothing more.
        rig.manager.stop(None).await.unwrap();
        assert_eq!(rig.log.stopped.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn one_tunnel_at_a_time_and_a_restart_replaces_the_host() {
        let rig = rig();
        set_password(&rig);
        rig.manager
            .start(request(Provider::CloudflaredQuick), local())
            .await
            .unwrap();
        let err = rig
            .manager
            .start(request(Provider::Tunnl), local())
            .await
            .unwrap_err();
        assert!(matches!(err, TunnelError::Busy(_)), "{err}");
        assert_eq!(rig.gateway.hosts().list(), ["first-name.trycloudflare.com"]);

        rig.manager.stop(None).await.unwrap();
        *rig.log.host.lock().unwrap() = "second-name.trycloudflare.com".to_owned();
        rig.manager
            .start(request(Provider::CloudflaredQuick), local())
            .await
            .unwrap();
        assert_eq!(
            rig.gateway.hosts().list(),
            ["second-name.trycloudflare.com"],
            "the old name is gone, the new one is allowed"
        );
        rig.manager.stop(None).await.unwrap();
    }

    #[tokio::test]
    async fn a_password_cleared_while_the_tunnel_starts_stops_it_again() {
        let rig = rig();
        set_password(&rig);
        let store = rig.gateway.password().clone();
        *rig.log.during_start.lock().unwrap() = Some(Box::new(move || {
            store.clear().unwrap();
        }));
        let err = rig
            .manager
            .start(request(Provider::CloudflaredQuick), local())
            .await
            .unwrap_err();
        assert!(matches!(err, TunnelError::NeedsPassword(_)), "{err}");
        assert_eq!(rig.log.stopped.load(Ordering::SeqCst), 1, "it was stopped");
        assert!(rig.gateway.hosts().list().is_empty());
        assert!(!WebFile::read(rig.dir.path()).on);
    }

    /// A storm is a reason to stop answering the password, never to hand an
    /// anonymous visitor the owner's tunnel: the tunnel stays up, says it is
    /// paused, and answers again once the pause is over.
    #[tokio::test]
    async fn a_storm_of_failed_sign_ins_pauses_the_tunnel_and_it_resumes() {
        let rig = rig_pausing(Duration::from_millis(60));
        set_password(&rig);
        rig.manager
            .start(request(Provider::CloudflaredQuick), local())
            .await
            .unwrap();
        // The global login limit trips: the same signal the real limiter sets.
        rig.gateway.storm().trip();
        until(|| rig.manager.file().why.is_some()).await;
        let file = WebFile::read(rig.dir.path());
        assert!(file.on, "the tunnel is not torn down: {file:?}");
        assert!(
            file.why
                .as_deref()
                .unwrap_or_default()
                .contains("burst of wrong passwords"),
            "{file:?}"
        );
        assert_eq!(
            rig.gateway.hosts().list(),
            ["first-name.trycloudflare.com"],
            "the host stays allowed while it is paused"
        );
        assert_eq!(
            rig.log.stopped.load(Ordering::SeqCst),
            0,
            "nothing stopped the tunnel"
        );
        // The pause ends by itself and the record says serving again.
        until(|| rig.manager.file().why.is_none()).await;
        let file = WebFile::read(rig.dir.path());
        assert!(file.on && file.why.is_none(), "{file:?}");
        assert!(rig.manager.edge().is_some(), "the gate keeps the edge");
        rig.manager.stop(None).await.unwrap();
        assert_eq!(rig.log.stopped.load(Ordering::SeqCst), 1);
    }

    /// NS6: the pause used to be slept out under the slot lock, so a stop waited
    /// for the whole pause. It must not.
    #[tokio::test]
    async fn a_tunnel_can_be_stopped_while_a_storm_pauses_it() {
        let rig = rig_pausing(Duration::from_secs(3600));
        set_password(&rig);
        rig.manager
            .start(request(Provider::CloudflaredQuick), local())
            .await
            .unwrap();
        rig.gateway.storm().trip();
        until(|| rig.manager.file().why.is_some()).await;
        tokio::time::timeout(Duration::from_secs(5), rig.manager.stop(Some("stopped")))
            .await
            .expect("stop does not wait out the pause")
            .unwrap();
        assert!(!WebFile::read(rig.dir.path()).on);
        assert_eq!(rig.log.stopped.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_real_global_limit_trips_the_storm_that_stops_it() {
        let rig = rig();
        set_password(&rig);
        rig.manager
            .start(request(Provider::CloudflaredQuick), local())
            .await
            .unwrap();
        // Thirty attempts from thirty addresses, then the thirty-first.
        for n in 0..crate::limits::LOGIN_GLOBAL {
            let ip = std::net::IpAddr::from([10, 0, 1, u8::try_from(n).unwrap()]);
            rig.gateway.limits().login(ip, false).unwrap();
        }
        rig.gateway
            .limits()
            .login(std::net::IpAddr::from([10, 0, 2, 1]), false)
            .unwrap_err();
        until(|| rig.manager.file().why.is_some()).await;
        assert!(rig.manager.file().on, "paused, not stopped");
        assert_eq!(rig.gateway.hosts().list(), ["first-name.trycloudflare.com"]);
    }

    #[tokio::test]
    async fn a_tunnel_that_dies_on_its_own_is_cleaned_up() {
        let rig = rig();
        set_password(&rig);
        rig.manager
            .start(request(Provider::CloudflaredQuick), local())
            .await
            .unwrap();
        *rig.log.dead.lock().unwrap() = Some("the cloudflared process ended (exit 1)".into());
        until(|| !rig.manager.file().on).await;
        assert!(rig.gateway.hosts().list().is_empty());
        assert_eq!(
            WebFile::read(rig.dir.path()).why.as_deref(),
            Some("the cloudflared process ended (exit 1)")
        );
    }

    #[tokio::test]
    async fn reset_clears_a_record_a_dead_service_left_on() {
        let rig = rig();
        WebFile {
            on: true,
            link: Some("https://old-one.trycloudflare.com".into()),
            ..WebFile::default()
        }
        .write(rig.dir.path())
        .unwrap();
        rig.manager.reset();
        let file = WebFile::read(rig.dir.path());
        assert!(!file.on);
        assert_eq!(file.link, None);
        assert!(file.why.unwrap().contains("restarted"));
    }

    #[tokio::test]
    async fn a_failed_start_is_recorded_off_with_the_reason() {
        #[derive(Debug)]
        struct Broken;
        impl TunnelFactory for Broken {
            fn create(
                &self,
                provider: Provider,
                _: &Options,
            ) -> Result<Box<dyn Tunnel>, TunnelError> {
                Err(TunnelError::NotInstalled {
                    program: provider.program(),
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock + Send + Sync> = Arc::new(SystemClock);
        let gateway = crate::Gateway::new(dir.path(), clock.clone());
        gateway
            .password()
            .set_with_cost("correct horse battery staple", 8, 1, 1)
            .unwrap();
        let manager = TunnelManager::new(dir.path(), &gateway, clock, Arc::new(Broken));
        let err = manager
            .start(request(Provider::Ngrok), local())
            .await
            .unwrap_err();
        assert!(matches!(err, TunnelError::NotInstalled { .. }));
        let file = WebFile::read(dir.path());
        assert!(!file.on);
        assert!(file.why.unwrap().contains("ngrok is not installed"));
    }
}
