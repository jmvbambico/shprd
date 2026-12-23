//! The default provider: this machine's own local network address.
//!
//! Nothing is installed and nothing leaves the network. A small forwarder
//! listens on the machine's local network IP (never on every interface) and
//! hands each connection to the loopback listener, so a phone on the same
//! network can open `http://192.168.x.x:<port>` and sign in with the login
//! password. The forwarder is a task of this process: it dies with the service.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Mutex;

use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use super::{BoxFuture, Provider, PublicEndpoint, Tunnel, TunnelError, TunnelState};

/// The local network provider, for one run of the service.
pub(crate) struct LocalTunnel {
    /// An address to use instead of finding one (a test's).
    ip: Option<IpAddr>,
    state: TunnelState,
    forwarder: Option<JoinHandle<()>>,
}

impl LocalTunnel {
    /// A tunnel on the machine's own address, or on `ip` when one is given.
    pub(crate) fn new(ip: Option<IpAddr>) -> Self {
        Self {
            ip,
            state: TunnelState::Down,
            forwarder: None,
        }
    }
}

/// This machine's local network IPv4 address, or [`None`] when it has no
/// network.
///
/// It asks the routing table which address a packet to a documentation-range
/// address would leave from; a UDP socket that is only `connect`ed sends
/// nothing.
pub(crate) fn lan_address() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// The loopback source ports of the connections this forwarder has open.
///
/// A forwarded connection reaches the service from loopback, so its peer
/// address alone cannot tell a visitor on the network from the person's own
/// client. The service asks [`is_forwarded`] instead.
static FORWARDED: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

fn forwarded() -> std::sync::MutexGuard<'static, BTreeSet<u16>> {
    FORWARDED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether `peer` is a connection the local network forwarder opened to the
/// service, so a visitor from the network and never the person's own client.
pub fn is_forwarded(peer: SocketAddr) -> bool {
    peer.ip().is_loopback() && forwarded().contains(&peer.port())
}

/// Takes a port out of [`FORWARDED`] when the connection ends.
struct Forwarded(u16);

impl Drop for Forwarded {
    fn drop(&mut self) {
        forwarded().remove(&self.0);
    }
}

/// Accepts on `listener` and forwards every connection to `local`, until the
/// task is dropped.
async fn forward(listener: TcpListener, local: SocketAddr) {
    while let Ok((mut visitor, _)) = listener.accept().await {
        tokio::spawn(async move {
            if let Ok(mut service) = TcpStream::connect(local).await {
                let _mark = service.local_addr().ok().map(|addr| {
                    forwarded().insert(addr.port());
                    Forwarded(addr.port())
                });
                let _ = tokio::io::copy_bidirectional(&mut visitor, &mut service).await;
            }
        });
    }
}

impl Tunnel for LocalTunnel {
    fn provider(&self) -> Provider {
        Provider::Local
    }

    fn version(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }

    fn start(&mut self, local: SocketAddr) -> BoxFuture<'_, Result<PublicEndpoint, TunnelError>> {
        Box::pin(async move {
            let ip = self
                .ip
                .or_else(|| lan_address().map(IpAddr::V4))
                .ok_or_else(|| {
                    TunnelError::Failed(
                        "this machine has no local network address: connect to a network, or \
                         pick another provider"
                            .to_owned(),
                    )
                })?;
            // The service's own port first, so the address reads like the
            // loopback one; any free port when that is taken.
            let listener = match TcpListener::bind((ip, local.port())).await {
                Ok(listener) => listener,
                Err(_) => TcpListener::bind((ip, 0)).await.map_err(|err| {
                    TunnelError::Failed(format!("could not listen on the local network: {err}"))
                })?,
            };
            let port = listener
                .local_addr()
                .map_err(|err| TunnelError::Failed(err.to_string()))?
                .port();
            let url = match ip {
                IpAddr::V4(ip) => format!("http://{ip}:{port}"),
                IpAddr::V6(ip) => format!("http://[{ip}]:{port}"),
            };
            let endpoint = PublicEndpoint::new(&url, Provider::Local).ok_or_else(|| {
                TunnelError::Failed("the local network address is not usable".to_owned())
            })?;
            self.forwarder = Some(tokio::spawn(forward(listener, local)));
            self.state = TunnelState::Up(endpoint.clone());
            Ok(endpoint)
        })
    }

    fn status(&mut self) -> BoxFuture<'_, TunnelState> {
        Box::pin(async move {
            if self.forwarder.as_ref().is_some_and(JoinHandle::is_finished) {
                self.forwarder = None;
                self.state = TunnelState::Failed {
                    why: "the local network listener stopped".to_owned(),
                };
            }
            self.state.clone()
        })
    }

    fn stop(&mut self) -> BoxFuture<'_, Result<(), TunnelError>> {
        Box::pin(async move {
            if let Some(forwarder) = self.forwarder.take() {
                forwarder.abort();
            }
            self.state = TunnelState::Down;
            Ok(())
        })
    }
}

impl Drop for LocalTunnel {
    fn drop(&mut self) {
        if let Some(forwarder) = self.forwarder.take() {
            forwarder.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn the_local_address_forwards_to_the_service_and_stops() {
        let service = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = service.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = service.accept().await {
                let mut buffer = [0u8; 4];
                let _ = socket.read_exact(&mut buffer).await;
                let _ = socket.write_all(b"pong").await;
            }
        });
        // Loopback stands in for the LAN address: the forwarder is the same.
        let mut tunnel = LocalTunnel::new(Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        let endpoint = tunnel.start(local).await.unwrap();
        assert!(endpoint.url().starts_with("http://127.0.0.1:"));
        assert!(!endpoint.public_internet);
        let mut visitor = TcpStream::connect(endpoint.host.as_str()).await.unwrap();
        visitor.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        visitor.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"pong");
        assert!(matches!(tunnel.status().await, TunnelState::Up(_)));
        tunnel.stop().await.unwrap();
        assert_eq!(tunnel.status().await, TunnelState::Down);
        tunnel.stop().await.unwrap();
    }

    #[tokio::test]
    async fn a_forwarded_connection_is_known_to_the_service_by_its_source_port() {
        let service = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = service.local_addr().unwrap();
        let (seen, peer) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, from) = service.accept().await.unwrap();
            let mut buffer = [0u8; 4];
            let _ = socket.read_exact(&mut buffer).await;
            let _ = seen.send((from, is_forwarded(from)));
            let _ = socket.write_all(b"pong").await;
        });
        let mut tunnel = LocalTunnel::new(Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        let endpoint = tunnel.start(local).await.unwrap();
        let mut visitor = TcpStream::connect(endpoint.host.as_str()).await.unwrap();
        visitor.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        visitor.read_exact(&mut reply).await.unwrap();
        let (from, forwarded_then) = peer.await.unwrap();
        assert!(forwarded_then, "a forwarded connection reads as forwarded");
        // A direct connection to the service is not one.
        assert!(!is_forwarded("127.0.0.1:1".parse().unwrap()));
        drop(visitor);
        tunnel.stop().await.unwrap();
        let _ = from;
    }
}
