//! Local profiles have a fixed network boundary. Internet profiles dial
//! an authenticated endpoint through Iroh's built-in relay set, without a
//! public address record or any caller-supplied URL.
use super::*;
use iroh::{
    EndpointAddr,
    endpoint::{Incoming, presets},
};
use std::net::SocketAddr;
use tokio::{sync::oneshot, time::timeout};

const ALPN: &[u8] = b"kilogram/direct/v2/local/1";
const MAX_FRAME: usize = MAX_BYTES + 4096;
const WAIT: Duration = Duration::from_secs(8);

#[derive(Serialize, Deserialize)]
pub(super) enum Action {
    Hello,
    Push(Envelope),
    Saved(RangeReceipt),
}
#[derive(Serialize, Deserialize)]
pub(super) enum Reply {
    Ready,
    Buffered,
    Stored(Receipt),
    Gap,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Packet {
    Join(pair::Proposal),
    Chat {
        scope: Id,
        signature: Vec<u8>,
        action: Action,
    },
}

#[derive(Serialize, Deserialize)]
pub(super) enum Response {
    Answer(pair::Answer),
    Chat { signature: Vec<u8>, reply: Reply },
    Refused,
}

pub(super) struct RequestIn {
    pub link: Connection,
    pub packet: Packet,
    pub response: oneshot::Sender<Response>,
}

/// Only a freshly established, relay-first connection has a grace period.
/// Start the clock at connection establishment, not when a user types.
pub(super) struct Link {
    pub conn: Connection,
    direct_until: Option<tokio::time::Instant>,
}

impl Link {
    fn new(conn: Connection) -> Self {
        let direct_until = (selected(&conn) == "relay")
            .then(|| tokio::time::Instant::now() + Duration::from_secs(1));
        Self { conn, direct_until }
    }

    async fn prefer_direct(&mut self) {
        use futures_core::Stream;
        let Some(until) = self.direct_until.take() else {
            return;
        };
        if until <= tokio::time::Instant::now() {
            return;
        }
        // Subscribe first so an upgrade during setup is never missed. On
        // timeout we use the normal authenticated fallback; the caller checks
        // the selected path again before opening a stream.
        let mut events = self.conn.path_events();
        let _ = tokio::time::timeout_at(until, async {
            while selected(&self.conn) == "relay" {
                if std::future::poll_fn(|cx| std::pin::Pin::new(&mut events).poll_next(cx))
                    .await
                    .is_none()
                {
                    break;
                }
            }
        })
        .await;
    }
}

pub(super) struct Outcome {
    pub scope: Option<Id>,
    pub serial: u64,
    pub result: Result<(Link, Response)>,
}

pub(super) async fn bind(
    key: iroh::SecretKey,
    network: Network,
    port: u16,
) -> Result<(Endpoint, u16)> {
    let builder = Endpoint::builder(presets::Minimal)
        .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
        .clear_address_lookup()
        .secret_key(key)
        .alpns(vec![ALPN.to_vec()]);
    if network.uses_relay() {
        ensure!(port == 0 || port == 1, "wrong internet profile");
        #[cfg(all(test, feature = "direct-tests"))]
        let builder = if network.relay_port.is_some() {
            builder.clear_ip_transports()
        } else {
            builder
        };
        let ep = builder.relay_mode(network.relay_mode()).bind().await?;
        return Ok((ep, 1));
    }
    let ip = network.local_ip();
    let ep = builder
        .clear_ip_transports()
        .clear_relay_transports()
        .bind_addr(SocketAddr::from((ip, port)))?
        .bind()
        .await?;
    let addresses = ep.bound_sockets();
    ensure!(
        addresses.len() == 1 && addresses[0].ip() == ip,
        "wrong bind address"
    );
    Ok((ep, addresses[0].port()))
}

pub(super) fn selected(c: &Connection) -> &'static str {
    let paths = c.paths();
    if let Some(p) = paths.iter().find(|p| p.is_selected()) {
        if p.is_relay() {
            "relay"
        } else if matches!(p.remote_addr(), iroh::TransportAddr::Ip(_)) {
            "direct"
        } else {
            "unknown"
        }
    } else {
        "unknown"
    }
}

fn relay_allowed(network: Network, url: &iroh::RelayUrl) -> bool {
    #[cfg(all(test, feature = "direct-tests"))]
    if network.relay_port.is_some() {
        return network.relay_mode().relay_map().contains(url);
    }
    static BUILT_IN: std::sync::LazyLock<Vec<iroh::RelayUrl>> =
        std::sync::LazyLock::new(|| iroh::RelayMode::Default.relay_map().urls());
    network.uses_relay() && BUILT_IN.contains(url)
}

pub(super) fn matches_route(network: Network, conn: &Connection, r: Route) -> bool {
    conn.paths().iter().any(|p| {
        p.is_selected()
            && match p.remote_addr() {
                iroh::TransportAddr::Ip(addr) => {
                    r.ip.is_unspecified() || (addr.ip() == r.ip && addr.port() == r.port)
                }
                iroh::TransportAddr::Relay(url) => {
                    r.ip.is_unspecified() && relay_allowed(network, url)
                }
                _ => false,
            }
    })
}

async fn connect(ep: &Endpoint, network: Network, route: Route) -> Result<Connection> {
    ensure!(network.allows(route.ip, route.port), "route unavailable");
    let id = iroh::EndpointId::from_bytes(&route.endpoint)?;
    let addr = if route.ip.is_unspecified() {
        ensure!(route.port == 1, "wrong route kind");
        let relays = network.relay_mode().relay_map().urls::<Vec<_>>();
        EndpointAddr::from_parts(id, relays.into_iter().map(iroh::TransportAddr::Relay))
    } else {
        EndpointAddr::new(id).with_ip_addr(SocketAddr::from((route.ip, route.port)))
    };
    let conn = ep.connect(addr, ALPN).await?;
    ensure!(
        conn.alpn() == ALPN && conn.remote_id() == id && matches_route(network, &conn, route),
        "unexpected transport path"
    );
    Ok(conn)
}

/// While the user conveys the response, try only the exact offered endpoint.
/// Drop the pending connect on cancellation. Never retransmit a sent proposal.
pub(super) async fn join(
    ep: Endpoint,
    network: Network,
    route: Route,
    p: pair::Proposal,
    reverse: Option<oneshot::Receiver<Connection>>,
) -> Result<(Link, Response)> {
    let Some(reverse) = reverse else {
        return exchange(ep, network, route, None, Packet::Join(p)).await;
    };
    let conn = tokio::select! {
        biased;
        result=reverse=>result.context("invitation cancelled")?,
        result=timeout(Duration::from_secs(180),async {
            loop {
                if let Ok(Ok(conn))=timeout(WAIT,connect(&ep,network,route)).await{return conn;}
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        })=>result?,
    };
    exchange(ep, network, route, Some(Link::new(conn)), Packet::Join(p)).await
}

pub(super) async fn connect_back(
    ep: Endpoint,
    route: Route,
    network: Network,
    tx: mpsc::Sender<RequestIn>,
) -> Result<()> {
    timeout(Duration::from_secs(24), async {
        let c = connect(&ep, network, route).await?;
        receive(&c, network, &tx).await
    })
    .await?
}

pub(super) async fn accept(
    incoming: Incoming,
    network: Network,
    tx: mpsc::Sender<RequestIn>,
    links: mpsc::Sender<Connection>,
) -> Result<()> {
    use iroh::endpoint::IncomingAddr;
    let allowed = match incoming.remote_addr() {
        IncomingAddr::Ip(SocketAddr::V4(addr)) => {
            network.uses_relay() || network.allows(*addr.ip(), addr.port())
        }
        IncomingAddr::Ip(SocketAddr::V6(_)) => network.uses_relay(),
        IncomingAddr::Relay { url, .. } => network.uses_relay() && relay_allowed(network, &url),
        _ => false,
    };
    if !allowed {
        incoming.refuse();
        anyhow::bail!("unexpected source address");
    }
    let conn = timeout(WAIT, async { incoming.await }).await??;
    ensure!(conn.alpn() == ALPN);
    if network.nearby_active() {
        let _ = links.try_send(conn.clone());
    }
    loop {
        receive(&conn, network, &tx).await?;
    }
}

async fn receive(conn: &Connection, network: Network, tx: &mpsc::Sender<RequestIn>) -> Result<()> {
    let (mut send, mut receive) = conn.accept_bi().await?;
    timeout(WAIT, async {
        let packet = decode::<Packet>(&receive.read_to_end(MAX_FRAME).await?)?;
        ensure!(
            conn.paths().iter().any(|p| p.is_selected()
                && match p.remote_addr() {
                    iroh::TransportAddr::Ip(SocketAddr::V4(addr)) =>
                        network.uses_relay() || network.allows(*addr.ip(), addr.port()),
                    iroh::TransportAddr::Ip(SocketAddr::V6(_)) => network.uses_relay(),
                    iroh::TransportAddr::Relay(url) =>
                        network.uses_relay() && relay_allowed(network, url),
                    _ => false,
                }),
            "unexpected incoming path"
        );
        if let Packet::Join(p) = &packet {
            ensure!(
                network.allows(p.route().ip, p.route().port)
                    && matches_route(network, conn, p.route()),
                "wrong claimed route"
            );
        }
        let (response, rx) = oneshot::channel();
        tx.send(RequestIn {
            link: conn.clone(),
            packet,
            response,
        })
        .await
        .map_err(|_| anyhow::anyhow!("owner stopped"))?;
        let bytes = postcard::to_allocvec(&rx.await?)?;
        ensure!(bytes.len() <= MAX_FRAME);
        send.write_all(&bytes).await?;
        send.finish()?;
        ensure!(send.stopped().await?.is_none());
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
pub(super) async fn exchange(
    ep: Endpoint,
    network: Network,
    route: Route,
    link: Option<Link>,
    packet: Packet,
) -> Result<(Link, Response)> {
    timeout(WAIT, async {
        let id = iroh::EndpointId::from_bytes(&route.endpoint)?;
        let mut link = match link {
            Some(link) if link.conn.close_reason().is_none() => link,
            _ => Link::new(connect(&ep, network, route).await?),
        };
        if matches!(
            packet,
            Packet::Chat {
                action: Action::Push(_),
                ..
            }
        ) {
            link.prefer_direct().await;
        }
        let conn = &link.conn;
        ensure!(
            conn.alpn() == ALPN && conn.remote_id() == id,
            "wrong connection"
        );
        ensure!(matches_route(network, conn, route), "unexpected path");
        let bytes = postcard::to_allocvec(&packet)?;
        ensure!(bytes.len() <= MAX_FRAME, "oversize packet");
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(&bytes).await?;
        send.finish()?;
        let response = decode(&recv.read_to_end(MAX_FRAME).await?)?;
        ensure!(matches_route(network, conn, route), "unexpected path");
        Ok((link, response))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "integration"]
    fn direct_return_connection_carries_original_proposal() -> Result<()> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let net = Network::local();
                let a = DeviceIdentity::generate()?;
                let b = DeviceIdentity::generate()?;
                let (ea, pa) = bind(iroh::SecretKey::from_bytes(&[1; 32]), net, 0).await?;
                let (eb, pb) = bind(iroh::SecretKey::from_bytes(&[2; 32]), net, 0).await?;
                let ra = Route {
                    device: a.device_id(),
                    endpoint: *ea.id().as_bytes(),
                    ip: net.bind,
                    port: pa,
                };
                let rb = Route {
                    device: b.device_id(),
                    endpoint: *eb.id().as_bytes(),
                    ip: net.bind,
                    port: pb,
                };
                let (mut invite, text) = pair::Invitation::issue(ra, &a)?;
                let (j, route, p) = pair::Joining::begin(rb, &b, &text)?;
                let (dest, challenge) = invite.return_route(ra.device, &p.response()?)?;
                invite.expect_return(challenge);
                let (tx, mut rx) = mpsc::channel(1);
                let callback = connect_back(ea.clone(), dest, net, tx);
                let receiver = async {
                    let req = rx.recv().await.context("no proposal")?;
                    let Packet::Join(p) = req.packet else {
                        anyhow::bail!("wrong packet")
                    };
                    let (left, answer) = invite.receive(&a, *req.link.remote_id().as_bytes(), p)?;
                    ensure!(req.response.send(Response::Answer(answer)).is_ok());
                    Ok::<_, anyhow::Error>(left.code())
                };
                let initiator = async {
                    let conn = eb.accept().await.context("no callback")?.await?;
                    ensure!(j.matches_reverse(net, &conn));
                    let (tx, rx) = oneshot::channel();
                    ensure!(tx.send(conn).is_ok());
                    let (link, reply) = join(eb.clone(), net, route, p, Some(rx)).await?;
                    ensure!(selected(&link.conn) == "direct" && link.direct_until.is_none());
                    let Response::Answer(answer) = reply else {
                        anyhow::bail!("wrong answer")
                    };
                    Ok::<_, anyhow::Error>(j.finish(rb.device, answer)?.code())
                };
                let result = timeout(WAIT, async {
                    tokio::try_join!(callback, receiver, initiator)
                })
                .await;
                ea.close().await;
                eb.close().await;
                let (_, left, right) = result??;
                ensure!(left == right);
                Ok(())
            })
    }
}
