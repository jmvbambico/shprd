//! Tunnels: how the loopback listener is reached from somewhere else.
//!
//! A [`Tunnel`] is one provider's way of putting `127.0.0.1:<port>` somewhere
//! else: the machine's own local network address (the default, nothing to
//! install), a Cloudflare quick tunnel, ngrok, Tailscale serve (a private
//! tailnet name), or tunnl.gg over `ssh -R`. They differ in everything
//! that matters for safety — who can reach the address, whether it is on the
//! public internet, what the address looks like — and agree on one rule, which
//! the [`TunnelManager`] enforces for all of them: **a provider that is not
//! Tailscale (the local network address included) does not start unless a login
//! password is set.** There is no flag
//! around it (M7d §4.3 rule 3, threat row 1).
//!
//! The researched design is M7d §4.3 (`_research/m7/M7d-web-remote.md`). Its
//! rules, and where they land here:
//!
//! * the person's own binaries from `PATH`, `--version` printed, nothing
//!   downloaded (threat row 17): [`SystemTunnels`] and [`TunnelState`]'s
//!   version;
//! * the `Host` allowlist holds the current endpoint and no other tunnel's:
//!   [`TunnelManager`] adds it on start and removes it on stop;
//! * one tunnel at a time, stopped on `web down`, on exit and after a storm of
//!   failed sign-ins ([`crate::limits::StormSignal`]);
//! * forwarded headers are trusted only where a provider's own agent sets them
//!   ([`edge`]): everything else, `X-Forwarded-For` included, is just text;
//! * the address is a credential and is never logged in full ([`parse::mask_url`]).

mod child;
mod edge;
mod local;
mod manager;
mod parse;
mod process;
mod providers;
mod state;
mod tailscale;

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;

pub use edge::{ClientHeader, Edge, client_address, over_tunnel, trusted_login};
pub use local::is_forwarded;
pub use manager::{StartRequest, TunnelManager};
pub use parse::{authority_of, mask_url, name_of, redact, strip_ansi};
pub use providers::{Options, SystemTunnels, TunnelFactory};
pub use state::{WebFile, qr_svg, qr_unicode};

/// A boxed future, so a [`Tunnel`] can be used as a trait object.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Which provider a tunnel is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    /// The machine's own local network address (`http://192.168.x.x:<port>`):
    /// a phone on the same network opens it. Nothing to install.
    Local,
    /// `cloudflared tunnel --url`: a random `trycloudflare.com` name, no account.
    CloudflaredQuick,
    /// `ngrok http <port>`.
    Ngrok,
    /// `tailscale serve`: a private name on the tailnet. Never Funnel.
    Tailscale,
    /// `ssh -R 80:… proxy.tunnl.gg`.
    Tunnl,
}

/// The providers, in the order a settings page lists them.
pub const PROVIDERS: [Provider; 5] = [
    Provider::Local,
    Provider::CloudflaredQuick,
    Provider::Ngrok,
    Provider::Tailscale,
    Provider::Tunnl,
];

impl Provider {
    /// The word `--tunnel` and the `web.tunnel` setting use.
    pub fn word(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::CloudflaredQuick => "cloudflared",
            Self::Ngrok => "ngrok",
            Self::Tailscale => "tailscale",
            Self::Tunnl => "tunnl",
        }
    }

    /// The provider a word names.
    pub fn parse(word: &str) -> Option<Provider> {
        PROVIDERS
            .into_iter()
            .find(|provider| provider.word() == word.trim())
    }

    /// Whether the address is reachable from the whole internet.
    pub fn public_internet(self) -> bool {
        !matches!(self, Self::Tailscale | Self::Local)
    }

    /// Whether a login password is a condition of starting.
    ///
    /// It is a gate input, not a warning: every provider but Tailscale serve
    /// puts the login page where people other than its owner can reach it (the
    /// whole internet, or everyone on the same network), so it needs a password.
    pub fn needs_password(self) -> bool {
        !matches!(self, Self::Tailscale)
    }

    /// Who is believed about the headers a request arrives with.
    pub fn trust(self) -> Trust {
        match self {
            Self::Tailscale => Trust::Tailnet,
            _ => Trust::Edge,
        }
    }

    /// The program this provider runs.
    pub fn program(self) -> &'static str {
        match self {
            Self::Tailscale => "tailscale",
            Self::Local => "shprd",
            Self::CloudflaredQuick => "cloudflared",
            Self::Ngrok => "ngrok",
            Self::Tunnl => "ssh",
        }
    }
}

/// What a provider's headers are believed for.
///
/// Every request reaches the service from `127.0.0.1`, so the peer is the
/// provider's agent whichever one it is, and the headers it adds cannot be told
/// from a visitor's own. Only Tailscale's are used, and only for who is asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// `tailscale serve` sets `Tailscale-User-Login` from the tailnet's own
    /// identity, and drops one a visitor sends.
    Tailnet,
    /// Nothing a tunnel's edge adds is believed: `X-Forwarded-For`,
    /// `Cf-Access-*` and the like are text any visitor can send.
    Edge,
}

/// Where a running tunnel can be reached.
///
/// The address is a credential for a quick tunnel, so `Debug` prints it masked
/// and the field is read through [`PublicEndpoint::url`], which a log line has
/// no reason to call.
#[derive(Clone, PartialEq, Eq)]
pub struct PublicEndpoint {
    url: String,
    /// The `Host` the address is reached under, `host[:port]`: what the
    /// allowlist is given.
    pub host: String,
    /// Whether the address is on the public internet.
    pub public_internet: bool,
    /// How its headers are treated.
    pub trust: Trust,
}

impl PublicEndpoint {
    /// An endpoint at `url`, whose host is the URL's own authority.
    ///
    /// `None` when the URL is not a plain `https://` name (`http://` for the
    /// local network provider, whose address is an IP): an address that cannot
    /// be an allowlist entry cannot be a tunnel.
    pub fn new(url: &str, provider: Provider) -> Option<Self> {
        let host = if provider == Provider::Local {
            authority_of(&format!("https://{}", url.strip_prefix("http://")?))?
        } else {
            authority_of(url)?
        };
        Some(Self {
            url: url.to_owned(),
            host,
            public_internet: provider.public_internet(),
            trust: provider.trust(),
        })
    }

    /// The full address. A credential: never log it.
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl std::fmt::Debug for PublicEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublicEndpoint")
            .field("url", &mask_url(&self.url))
            .field("public_internet", &self.public_internet)
            .field("trust", &self.trust)
            .finish_non_exhaustive()
    }
}

/// Where a tunnel is in its life.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelState {
    /// Not running.
    Down,
    /// Started, and the address is not known yet.
    Starting,
    /// Running at an address.
    Up(PublicEndpoint),
    /// It stopped by itself or never came up.
    Failed {
        /// Why, in words that carry no address.
        why: String,
    },
}

/// Why a tunnel did not start, or could not be stopped.
#[derive(Debug, thiserror::Error)]
pub enum TunnelError {
    /// The provider's program is not on `PATH`. Nothing is downloaded.
    #[error(
        "{program} is not installed (not found on PATH); shprd never downloads a tunnel program"
    )]
    NotInstalled {
        /// The program looked for.
        program: &'static str,
    },
    /// A public tunnel was asked for with no password to stand in front of it.
    #[error("{0}")]
    NeedsPassword(String),
    /// A tunnel is already up, or starting.
    #[error("a tunnel is already {0}; stop it first (one tunnel at a time)")]
    Busy(&'static str),
    /// The provider's settings are missing or malformed.
    #[error("{0}")]
    Config(String),
    /// The provider would put the service somewhere it must not be.
    #[error("{0}")]
    Refused(String),
    /// The provider's program ran and did not give an address in time, or died.
    #[error("{0}")]
    Failed(String),
}

/// One provider's way of reaching the service.
///
/// A tunnel is stateful — it owns the child process or the Tailscale mapping it
/// started — and one value is one tunnel. The methods box their futures so a
/// manager can hold any provider (or a test's fake) as `Box<dyn Tunnel>`.
pub trait Tunnel: Send {
    /// Which provider this is.
    fn provider(&self) -> Provider;

    /// Whether the address is on the public internet.
    fn public_internet(&self) -> bool {
        self.provider().public_internet()
    }

    /// Whether a login password must be set to start. A manager refuses to
    /// start a tunnel that says `true` unless one is.
    fn needs_password(&self) -> bool {
        self.provider().needs_password() || self.public_internet()
    }

    /// How the provider's headers are treated.
    fn trust(&self) -> Trust {
        self.provider().trust()
    }

    /// The first line of the provider program's `--version`, for the banner.
    fn version(&self) -> BoxFuture<'_, Option<String>>;

    /// Starts the tunnel to `local` and answers where it can be reached.
    fn start(&mut self, local: SocketAddr) -> BoxFuture<'_, Result<PublicEndpoint, TunnelError>>;

    /// Where the tunnel is now. A child that has exited is `Failed`.
    fn status(&mut self) -> BoxFuture<'_, TunnelState>;

    /// The pid and program of the child process behind the tunnel, when it is
    /// one, so a crash cannot leave it running unnoticed.
    fn child(&self) -> Option<(u32, std::path::PathBuf)> {
        None
    }

    /// Stops the tunnel and releases what it held. Stopping twice is not an
    /// error.
    fn stop(&mut self) -> BoxFuture<'_, Result<(), TunnelError>>;
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn the_settings_words_are_the_providers_words() {
        let words: Vec<&str> = PROVIDERS.iter().map(|provider| provider.word()).collect();
        assert_eq!(words, shprd_core::settings::WEB_TUNNEL_WORDS);
        for provider in PROVIDERS {
            assert_eq!(Provider::parse(provider.word()), Some(provider));
        }
        assert_eq!(Provider::parse("nope"), None);
    }

    #[test]
    fn the_providers_are_listed_default_first_then_alphabetically() {
        let words: Vec<&str> = PROVIDERS.iter().map(|provider| provider.word()).collect();
        assert_eq!(
            words,
            ["local", "cloudflared", "ngrok", "tailscale", "tunnl"]
        );
        let mut rest = words[1..].to_vec();
        rest.sort_unstable();
        assert_eq!(rest, words[1..]);
        assert_eq!(Provider::parse("cloudflared-named"), None);
    }

    #[test]
    fn only_tailscale_skips_the_password_and_only_local_and_tailscale_are_not_public() {
        for provider in PROVIDERS {
            assert_eq!(provider.needs_password(), provider != Provider::Tailscale);
            assert_eq!(
                provider.public_internet(),
                !matches!(provider, Provider::Tailscale | Provider::Local)
            );
        }
    }

    #[test]
    fn a_local_endpoint_is_a_plain_http_ip_address() {
        let endpoint = PublicEndpoint::new("http://192.168.1.20:18080", Provider::Local)
            .expect("a LAN address");
        assert_eq!(endpoint.host, "192.168.1.20:18080");
        assert!(!endpoint.public_internet);
        assert!(PublicEndpoint::new("https://192.168.1.20:18080", Provider::Local).is_none());
        assert!(PublicEndpoint::new("http://192.168.1.20:18080", Provider::Ngrok).is_none());
    }

    #[test]
    fn an_endpoint_prints_masked() {
        let endpoint = PublicEndpoint::new(
            "https://quiet-green-river.trycloudflare.com",
            Provider::Tunnl,
        )
        .expect("a plain name");
        let shown = format!("{endpoint:?}");
        assert!(!shown.contains("quiet-green"), "{shown}");
        assert!(PublicEndpoint::new("http://x.example.com", Provider::Tunnl).is_none());
    }
}
