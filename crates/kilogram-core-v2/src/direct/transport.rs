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
pub(super) const WAIT: Duration = Duration::from_secs(8);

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

// A QUIC dial started while disconnected may still be sleeping on a lost
// handshake. Only a *new* relay-ready edge during a handover can start one
// more handshake. Neither future opens a stream or sees the application packet.
async fn on_ready<T, E, F: Future<Output = std::result::Result<T, E>>>(
    dial: impl Fn() -> F,
    ready: impl Future<Output = Duration>,
) -> std::result::Result<T, E> {
    let first = dial();
    tokio::pin!(first);
    let elapsed = tokio::select! {
        biased;
        result = &mut first => return result,
        elapsed = ready => elapsed,
    };
    let margin = Duration::from_secs(1);
    if elapsed < margin || elapsed > WAIT - margin {
        return first.await;
    }
    phase("fresh_handshake");
    let fresh = dial();
    tokio::pin!(fresh);
    tokio::select! {
        biased;
        result = &mut first => match result { Ok(c) => Ok(c), Err(_) => fresh.await },
        result = &mut fresh => match result { Ok(c) => Ok(c), Err(_) => first.await },
    }
}

async fn connect(
    ep: &Endpoint,
    network: Network,
    route: Route,
    handover: bool,
) -> Result<Connection> {
    ensure!(network.allows(route.ip, route.port), "route unavailable");
    let id = iroh::EndpointId::from_bytes(&route.endpoint)?;
    let addr = if route.ip.is_unspecified() {
        ensure!(route.port == 1, "wrong route kind");
        let relays = network.relay_mode().relay_map().urls::<Vec<_>>();
        EndpointAddr::from_parts(id, relays.into_iter().map(iroh::TransportAddr::Relay))
    } else {
        EndpointAddr::new(id).with_ip_addr(SocketAddr::from((route.ip, route.port)))
    };
    phase("dial");
    let conn = if handover && network.uses_relay() {
        let start = Instant::now();
        on_ready(|| ep.connect(addr.clone(), ALPN), async {
            ep.online().await;
            phase("relay_ready");
            start.elapsed()
        })
        .await?
    } else {
        ep.connect(addr, ALPN).await?
    };
    ensure!(
        conn.alpn() == ALPN && conn.remote_id() == id && matches_route(network, &conn, route),
        "unexpected transport path"
    );
    phase("connected");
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
        return exchange(ep, network, route, None, Packet::Join(p), false).await;
    };
    let conn = tokio::select! {
        biased;
        result=reverse=>result.context("invitation cancelled")?,
        result=timeout(Duration::from_secs(180),async {
            loop {
                if let Ok(Ok(conn))=timeout(WAIT,connect(&ep,network,route,false)).await{return conn;}
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        })=>result?,
    };
    exchange(
        ep,
        network,
        route,
        Some(Link::new(conn)),
        Packet::Join(p),
        false,
    )
    .await
}

pub(super) async fn connect_back(
    ep: Endpoint,
    route: Route,
    network: Network,
    tx: mpsc::Sender<RequestIn>,
) -> Result<()> {
    timeout(Duration::from_secs(24), async {
        let c = connect(&ep, network, route, false).await?;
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
    handover: bool,
) -> Result<(Link, Response)> {
    timeout(WAIT, async {
        let id = iroh::EndpointId::from_bytes(&route.endpoint)?;
        let mut link = match link {
            Some(link) if link.conn.close_reason().is_none() => link,
            _ => Link::new(connect(&ep, network, route, handover).await?),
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
        phase(selected(conn));
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(&bytes).await?;
        send.finish()?;
        phase("request_finished");
        let response = decode(&recv.read_to_end(MAX_FRAME).await?)?;
        phase("reply_received");
        ensure!(matches_route(network, conn, route), "unexpected path");
        Ok((link, response))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_handover_ready_only_before_payload() -> Result<()> {
        use std::{cell::Cell, future::ready};
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let dials = Cell::new(0);
                let delay = Duration::from_secs(2);
                let winner = on_ready(
                    || {
                        let n = dials.get() + 1;
                        dials.set(n);
                        async move {
                            if n == 1 {
                                // A single yield can complete on the next select poll.
                                timeout(Duration::from_secs(1), std::future::pending::<()>())
                                    .await?;
                            }
                            Ok::<_, anyhow::Error>(n)
                        }
                    },
                    ready(delay),
                )
                .await?;
                ensure!(winner == 2 && dials.get() == 2);
                for t in [Duration::ZERO, delay, WAIT] {
                    dials.set(0);
                    let first = on_ready(
                        || {
                            dials.set(dials.get() + 1);
                            ready(Ok::<_, anyhow::Error>(true))
                        },
                        ready(t),
                    )
                    .await?;
                    ensure!(first && dials.get() == 1);
                }
                // A failed fresh handshake must not throw away the first.
                for t in [Duration::ZERO, delay, WAIT] {
                    dials.set(0);
                    let failed = &tokio::sync::Notify::new();
                    let first = on_ready(
                        || {
                            let n = dials.get() + 1;
                            dials.set(n);
                            async move {
                                if n == 2 {
                                    failed.notify_one();
                                    anyhow::bail!("second handshake failed");
                                }
                                if t == delay {
                                    timeout(Duration::from_secs(1), failed.notified()).await?;
                                } else {
                                    tokio::task::yield_now().await;
                                }
                                Ok::<_, anyhow::Error>(n)
                            }
                        },
                        ready(t),
                    )
                    .await?;
                    ensure!(first == 1 && dials.get() == if t == delay { 2 } else { 1 });
                }
                Ok(())
            })
    }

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
