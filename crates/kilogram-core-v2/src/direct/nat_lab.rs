//! Hermetic tests. No DNS, public relay, router configuration or peer-supplied
//! forwarding address. Each simulated WAN has exactly two bound clients.
use super::*;
use iroh_relay::server::{Server, ServerConfig};
use std::net::SocketAddr;
use tokio::{net::UdpSocket, time::timeout};

mod traversal;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    // Same mapping as discovery, accepts any source on that mapping.
    Open,
    // Same mapping, inbound source must have been contacted.
    Restricted,
    // A different mapping for the other peer than for discovery,
    // with an address-and-port-dependent filter.
    Dependent,
    Blocked,
}

struct Gateway {
    client: UdpSocket,
    public: [UdpSocket; 2],
    policy: Policy,
    // Which remote port did we contact, through which local mapping?
    contacted: [[bool; 2]; 2],
}

async fn socket() -> Result<UdpSocket> {
    Ok(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?)
}

impl Gateway {
    async fn new(policy: Policy) -> Result<Self> {
        Ok(Self {
            client: socket().await?,
            public: [socket().await?, socket().await?],
            policy,
            contacted: [[false; 2]; 2],
        })
    }

    // One deterministic datagram turn. The advertised port has index 0.
    // Forward using the sender's external socket so the receiver sees the
    // real translated source and can reply to it. A drop is a decision by
    // the filter, not an inference from elapsed time.
    async fn send(&mut self, to: &Self, target: usize, seq: u8) -> Result<Option<usize>> {
        ensure!(target < 2);
        let source = usize::from(self.policy == Policy::Dependent);
        self.contacted[source][target] = true;
        self.client
            .send_to(&[seq], to.public[target].local_addr()?)
            .await?;
        let mut data = [0; 8];
        let (n, src) = to.public[target].recv_from(&mut data).await?;
        ensure!(src == self.client.local_addr()? && data[..n] == [seq]);
        let allow = match to.policy {
            Policy::Open => target == 0,
            Policy::Restricted | Policy::Dependent => to.contacted[target][source],
            Policy::Blocked => false,
        };
        if !allow || self.policy == Policy::Blocked {
            return Ok(None);
        }
        self.public[source]
            .send_to(&data[..n], to.client.local_addr()?)
            .await?;
        let (n, observed) = to.client.recv_from(&mut data).await?;
        ensure!(observed == self.public[source].local_addr()? && data[..n] == [seq]);
        Ok(Some(source))
    }
}

#[test]
#[ignore = "integration"]
fn direct_nat_mapping_matrix() -> Result<()> {
    use Policy::*;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            timeout(Duration::from_secs(5), async {
                for x in [Open, Restricted, Dependent, Blocked] {
                    for y in [Open, Restricted, Dependent, Blocked] {
                        let mut a = Gateway::new(x).await?;
                        let mut b = Gateway::new(y).await?;
                        // Try a single blind direction, then the coordinated
                        // reverse probe. A received datagram reveals its source.
                        let first = a.send(&b, 0, 1).await?;
                        ensure!(first.is_some() == (y == Open && x != Blocked));
                        let second = b.send(&a, first.unwrap_or(0), 2).await?;
                        let round_trip = if let Some(port) = second {
                            a.send(&b, port, 3).await?.is_some()
                        } else {
                            false
                        };
                        let reachable = matches!(
                            (x, y),
                            (Open, Open | Restricted | Dependent)
                                | (Restricted | Dependent, Open)
                                | (Restricted, Restricted)
                        );
                        ensure!(round_trip == reachable, "mapping/filter outcome");
                    }
                }
                Ok::<_, anyhow::Error>(())
            })
            .await?
        })
}

async fn endpoint(seed: u8, relay: Option<Network>, ip: bool) -> Result<Endpoint> {
    let mut builder = transport::builder(iroh::SecretKey::from_bytes(&[seed; 32]), transport::ALPN)
        .clear_ip_transports()
        .clear_relay_transports();
    if ip {
        builder = builder.bind_addr((Ipv4Addr::LOCALHOST, 0))?;
    }
    if let Some(net) = relay {
        builder = builder.relay_mode(net.relay_mode());
    }
    Ok(builder.bind().await?)
}

async fn pair(
    a: &Endpoint,
    b: &Endpoint,
    net: Network,
    route: Route,
    hint: SocketAddr,
    expected: &str,
) -> Result<(Connection, Connection)> {
    let client = async {
        let c = transport::connect(a, net, route, false, None, Some(hint)).await?;
        ensure!(c.remote_id() == b.id() && transport::selected(&c) == expected);
        let (mut tx, mut rx) = c.open_bi().await?;
        tx.write_all(b"hello").await?;
        tx.finish()?;
        ensure!(rx.read_to_end(4).await? == b"pong");
        Ok::<_, anyhow::Error>(c)
    };
    let server = async {
        let c = b.accept().await.context("listener closed")?.await?;
        ensure!(c.remote_id() == a.id() && c.alpn() == transport::ALPN);
        let (mut tx, mut rx) = c.accept_bi().await?;
        ensure!(rx.read_to_end(5).await? == b"hello");
        tx.write_all(b"pong").await?;
        tx.finish()?;
        Ok::<_, anyhow::Error>(c)
    };
    tokio::try_join!(client, server)
}

// A still sees the previous B over IP. A fresh instance of B is reachable
// only via relay and can open a stream before the previous path expires.
#[test]
#[ignore = "integration"]
fn direct_new_relay_during_old_ip() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut cfg = ServerConfig::default();
            cfg.relay = Some(relay_tests::local_relay_config()?);
            let relay = Server::spawn(cfg).await?;
            let mut net = Network::internet();
            net.relay_port = Some(relay.http_addr().context("missing listener")?.port());
            let run = timeout(Duration::from_secs(12), async {
                let a = endpoint(81, Some(net), true).await?;
                let old = endpoint(82, None, true).await?;
                let new = endpoint(82, Some(net), false).await?;
                ensure!(old.id() == new.id());
                tokio::join!(a.online(), new.online());
                let ip = old.bound_sockets()[0];
                let id = DeviceIdentity::generate()?.device_id();
                let mut route = Route {
                    ip: Ipv4Addr::UNSPECIFIED,
                    port: 1,
                    device: id,
                    endpoint: *old.id().as_bytes(),
                };
                let (warm, _other) = pair(&a, &old, net, route, ip, "direct").await?;
                route.endpoint = *a.id().as_bytes();
                let client = async {
                    let c = transport::connect(&new, net, route, false, None, None).await?;
                    ensure!(c.remote_id() == a.id() && transport::selected(&c) == "relay");
                    let (mut tx, mut rx) = c.open_bi().await?;
                    tx.write_all(b"new").await?;
                    tx.finish()?;
                    ensure!(rx.read_to_end(4).await? == b"pong");
                    Ok::<_, anyhow::Error>(c)
                };
                let server = async {
                    let c = a.accept().await.context("listener closed")?.await?;
                    ensure!(c.remote_id() == new.id() && c.alpn() == transport::ALPN);
                    let (mut tx, mut rx) = c.accept_bi().await?;
                    ensure!(rx.read_to_end(3).await? == b"new");
                    ensure!(
                        c.paths().iter().any(|p| p.is_relay()),
                        "no relay on new connection"
                    );
                    ensure!(
                        transport::selected(&c) == "relay",
                        "new relay stream has no usable selection: {}",
                        transport::selected(&c)
                    );
                    tx.write_all(b"pong").await?;
                    tx.finish()?;
                    Ok::<_, anyhow::Error>(c)
                };
                let result = tokio::try_join!(server, client);
                let retained =
                    warm.close_reason().is_none() && transport::selected(&warm) == "direct";
                tokio::join!(a.close(), old.close(), new.close());
                result?;
                ensure!(retained, "lost previous direct connection");
                Ok::<_, anyhow::Error>(())
            })
            .await;
            relay.shutdown().await?;
            run?
        })
}

// Hold the published mapping throughout both handshakes. Stopping this pump
// silently drops subsequent traffic, without racing Windows socket teardown.
async fn forward(socket: &UdpSocket, left: SocketAddr, right: SocketAddr) -> Result<()> {
    let mut buf = vec![0; 65536];
    loop {
        let (n, src) = socket.recv_from(&mut buf).await?;
        let dst = if src == left {
            right
        } else if src == right {
            left
        } else {
            continue;
        };
        socket.send_to(&buf[..n], dst).await?;
    }
}

#[test]
#[ignore = "integration"]
fn direct_recent_reconnect_and_fallback() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut cfg = ServerConfig::default();
            cfg.relay = Some(relay_tests::local_relay_config()?);
            let relay = Server::spawn(cfg).await?;
            let mut net = Network::internet();
            net.relay_port = Some(relay.http_addr().context("missing listener")?.port());
            let run = timeout(Duration::from_secs(12), async {
                let b = endpoint(98, None, true).await?;
                let route = Route {
                    ip: Ipv4Addr::UNSPECIFIED,
                    port: 1,
                    device: DeviceIdentity::generate()?.device_id(),
                    endpoint: *b.id().as_bytes(),
                };
                let sink = socket().await?;
                let addr = sink.local_addr()?;
                let mut routes = routes::Routes::default();
                let scope = [11; 32];
                let mut candidate = addr;
                for step in 0..2 {
                    // A fresh instance has no in-library remote map. B has no
                    // relay path at all, so the second handshake requires the hint.
                    let a = endpoint(97, None, true).await?;
                    tokio::select! {
                        result = async {
                            let (client, server) = pair(&a, &b, net, route, candidate, "direct").await?;
                            routes.sent(scope, &client);
                            client.close(0u32.into(), b"cycle");
                            server.closed().await;
                            Ok::<_, anyhow::Error>(())
                        } => result?,
                        result = forward(&sink, a.bound_sockets()[0], b.bound_sockets()[0]) => result?,
                    }
                    a.close().await;
                    candidate = routes
                        .take_recent(net, route.endpoint)
                        .context("no recent address")?;
                    ensure!(candidate == addr && routes.take_recent(net, route.endpoint).is_none());
                    if step == 1 {
                        phase("test_recent_reconnected");
                    }
                }
                b.close().await;
                drop(b);
                // Keep the stale target silent. The peer now has only a relay.
                // Observe an Initial to that target AND a working relay on the
                // very same connect call with no retry timer or external hosts.
                let a = endpoint(97, Some(net), true).await?;
                let b = endpoint(98, Some(net), false).await?;
                tokio::join!(a.online(), b.online());
                let mut buf = [0; 2048];
                let ((client, server), (n, src)) =
                    tokio::try_join!(pair(&a, &b, net, route, candidate, "relay"), async {
                        loop {
                            let packet = sink.recv_from(&mut buf).await?;
                            if packet.1 == a.bound_sockets()[0] {
                                break Ok::<_, anyhow::Error>(packet);
                            }
                        }
                    })?;
                ensure!(
                    n > 0 && src == a.bound_sockets()[0] && transport::selected(&server) == "relay"
                );
                client.close(0u32.into(), b"done");
                tokio::join!(a.close(), b.close());
                phase("test_recent_stale_relay");
                Ok::<_, anyhow::Error>(())
            })
            .await;
            relay.shutdown().await?;
            run?
        })
}
