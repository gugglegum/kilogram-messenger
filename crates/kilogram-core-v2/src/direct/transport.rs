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

// Both QUIC roles must service streams opened by the peer.
pub(super) const ALPN: &[u8] = b"kilogram/direct/v2/local/2";
const MAX_FRAME: usize = MAX_BYTES + 4096;
// Outside the postcard packet discriminants. A bidirectional transport
// check contains no invitation, identity material, or application operation.
pub(super) const CHECK: &[u8] = b"\xffKG/check/1";
pub(super) const WAIT: Duration = Duration::from_secs(8);

#[derive(Serialize, Deserialize)]
pub(super) enum Action {
    Hello,
    Push(Envelope),
    Saved(RangeReceipt),
    Read {
        through: u64,
        event: Id,
    },
    Typing(bool),
    Fetch {
        token: Id,
        part: u32,
        #[serde(skip)]
        window: u8,
    },
}
#[derive(Serialize, Deserialize)]
pub(super) enum Reply {
    Ready,
    Buffered,
    Stored(Receipt),
    Gap,
    Part(Vec<u8>),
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
    pub fresh: Option<usize>,
    pub link: Connection,
    pub packet: Packet,
    pub response: oneshot::Sender<Response>,
}

pub(super) enum Completion {
    Reply((Connection, Response)),
    Primed(Connection, iroh::endpoint::RecvStream),
}

pub(super) struct Outcome {
    pub scope: Option<Id>,
    pub serial: u64,
    pub result: Result<Completion>,
}

pub(super) fn builder(key: iroh::SecretKey, alpn: &[u8]) -> iroh::endpoint::Builder {
    Endpoint::builder(presets::Minimal)
        .min_relay_protocol_version(iroh::RelayProtocolVersion::V3)
        .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
        .clear_address_lookup()
        .secret_key(key)
        .alpns(vec![alpn.to_vec()])
}

#[cfg(all(test, feature = "direct-tests"))]
pub(super) fn with_renewal(builder: iroh::endpoint::Builder) -> iroh::endpoint::Builder {
    let mut report = iroh::endpoint::NetReportConfig::default();
    report.recover_ipv4 = true;
    builder.net_report_config(report)
}

// This only ranks candidates for the first round. Do not select or bind
// a device, override system routes, or reject an isolated LAN.
fn routed_lan() -> Vec<Ipv4Addr> {
    let mut hints = Vec::new();
    for nic in ipconfig::get_adapters().unwrap_or_default() {
        if nic.oper_status() != ipconfig::OperStatus::IfOperStatusUp
            || !matches!(
                nic.if_type(),
                ipconfig::IfType::EthernetCsmacd | ipconfig::IfType::Ieee80211
            )
            || !nic
                .gateways()
                .iter()
                .any(|ip| ip.is_ipv4() && !ip.is_unspecified())
        {
            continue;
        }
        hints.extend(nic.ip_addresses().iter().filter_map(|ip| match ip {
            std::net::IpAddr::V4(v4) if !v4.is_link_local() && !v4.is_unspecified() => Some(*v4),
            _ => None,
        }));
    }
    hints
}

pub(super) fn internet(builder: iroh::endpoint::Builder) -> iroh::endpoint::Builder {
    let mut config = iroh::endpoint::NetReportConfig::default();
    config.recover_ipv4 = true;
    config.stun_ipv4 = true;
    config.prefer_https_relay = true;
    config.preferred_ipv4 = Some(routed_lan);
    builder.net_report_config(config)
}

pub(super) fn via_relays(id: iroh::EndpointId, network: Network) -> EndpointAddr {
    let relays = network.relay_mode().relay_map().urls::<Vec<_>>();
    EndpointAddr::from_parts(id, relays.into_iter().map(iroh::TransportAddr::Relay))
}

pub(super) async fn bind(
    key: iroh::SecretKey,
    network: Network,
    port: u16,
) -> Result<(Endpoint, u16)> {
    let builder = builder(key, ALPN);
    if network.uses_relay() {
        ensure!(port == 0 || port == 1, "wrong internet profile");
        #[cfg(all(test, feature = "direct-tests"))]
        let builder = if network.relay_port.is_some() {
            builder.clear_ip_transports()
        } else {
            builder
        };
        let ep = internet(builder)
            .relay_mode(network.relay_mode())
            .bind()
            .await?;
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

pub(super) fn relay_allowed(network: Network, url: &iroh::RelayUrl) -> bool {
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

// For non-replayable traffic only race handshakes.
async fn on_ready<T, E, F: Future<Output = std::result::Result<T, E>>>(
    mut dial: impl FnMut() -> F,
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
    first_success(first, dial()).await
}

pub(super) async fn first_success<T, E>(
    first: impl Future<Output = std::result::Result<T, E>>,
    fresh: impl Future<Output = std::result::Result<T, E>>,
) -> std::result::Result<T, E> {
    tokio::pin!(first);
    tokio::pin!(fresh);
    tokio::select! {
        biased;
        result = &mut first => match result { Ok(c) => Ok(c), Err(_) => fresh.await },
        result = &mut fresh => match result { Ok(c) => Ok(c), Err(_) => first.await },
    }
}

async fn relay_edge(ep: &Endpoint, start: Instant) -> Duration {
    ep.online().await;
    phase("relay_ready");
    let elapsed = start.elapsed();
    if elapsed >= Duration::from_secs(1) {
        return elapsed;
    }
    std::future::pending().await
}

// Use a distinct mixed destination for this handshake and its retransmits.
// The first connection remains eligible, including any upgrade to a direct path.
pub(super) async fn alternative(
    ep: &Endpoint,
    addr: EndpointAddr,
    alpn: &[u8],
    current: iroh::RelayUrl,
) -> Result<Connection> {
    let opts = iroh::endpoint::ConnectOptions::new().alternative_to(current);
    let id = addr.id;
    let conn = ep.connect_with_opts(addr, alpn, opts).await?.await?;
    ensure!(conn.remote_id() == id && conn.alpn() == alpn);
    Ok(conn)
}

pub(super) async fn connect(
    ep: &Endpoint,
    network: Network,
    route: Route,
    handover: bool,
    recent: Option<SocketAddr>,
) -> Result<Connection> {
    ensure!(network.allows(route.ip, route.port), "route unavailable");
    let id = iroh::EndpointId::from_bytes(&route.endpoint)?;
    let normal = if route.ip.is_unspecified() {
        ensure!(route.port == 1, "wrong route kind");
        via_relays(id, network)
    } else {
        EndpointAddr::new(id).with_ip_addr(SocketAddr::from((route.ip, route.port)))
    };
    let mut first = recent.filter(|_| network.uses_relay() && !handover);
    let mut dial = || {
        let mut addr = normal.clone();
        if let Some(hint) = first.take() {
            phase("recent_direct_hint");
            addr = addr.with_ip_addr(hint);
        }
        ep.connect(addr, ALPN)
    };
    phase("dial");
    let conn = if handover && network.uses_relay() {
        on_ready(dial, relay_edge(ep, Instant::now())).await?
    } else {
        dial().await?
    };
    ensure!(
        conn.alpn() == ALPN && conn.remote_id() == id && matches_route(network, &conn, route),
        "unexpected transport path"
    );
    phase("connected");
    #[cfg(debug_assertions)]
    super::wire_trace::watch(&conn);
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
) -> Result<(Connection, Response)> {
    let Some(reverse) = reverse else {
        return exchange(ep, network, route, None, Packet::Join(p), false).await;
    };
    let conn = tokio::select! {
        biased;
        result=reverse=>result.context("invitation cancelled")?,
        result=timeout(Duration::from_secs(180),async {
            loop {
                if let Ok(Ok(conn))=timeout(WAIT,connect(&ep,network,route,false,None)).await{return conn;}
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        })=>result?,
    };
    exchange(ep, network, route, Some(conn), Packet::Join(p), false).await
}

pub(super) async fn connect_back(
    ep: Endpoint,
    route: Route,
    network: Network,
    tx: mpsc::Sender<RequestIn>,
) -> Result<()> {
    timeout(Duration::from_secs(24), async {
        let c = connect(&ep, network, route, false, None).await?;
        receive(&c, network, &tx, true, None).await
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
    phase("incoming_handshake");
    let conn = timeout(WAIT, async { incoming.await })
        .await
        .inspect_err(|_| phase("incoming_handshake_deadline"))?
        .inspect_err(|_| phase("incoming_handshake_error"))?;
    phase("incoming_connected");
    ensure!(conn.alpn() == ALPN);
    #[cfg(debug_assertions)]
    super::wire_trace::watch(&conn);
    if network.nearby_active() {
        let _ = links.try_send(conn.clone());
    }
    serve(conn, network, tx).await
}

pub(super) async fn serve(
    conn: Connection,
    network: Network,
    tx: mpsc::Sender<RequestIn>,
) -> Result<()> {
    loop {
        receive(&conn, network, &tx, false, None)
            .await
            .inspect_err(|_| {
                phase(if conn.close_reason().is_some() {
                    "incoming_closed"
                } else {
                    // A cached sending handle must never keep a broken reader alive.
                    conn.close(0u32.into(), b"stream failed");
                    "incoming_failed"
                });
            })?;
    }
}

pub(super) async fn serve_fresh(
    conn: &Connection,
    parent: &Connection,
    scope: Id,
    network: Network,
    tx: &mpsc::Sender<RequestIn>,
) -> Result<()> {
    ensure!(conn.remote_id() == parent.remote_id() && conn.alpn() == parent.alpn());
    loop {
        receive(conn, network, tx, false, Some((parent, scope))).await?;
    }
}

async fn receive(
    conn: &Connection,
    network: Network,
    tx: &mpsc::Sender<RequestIn>,
    callback: bool,
    fresh: Option<(&Connection, Id)>,
) -> Result<()> {
    let (mut send, mut receive) = conn.accept_bi().await?;
    phase("incoming_stream");
    timeout(WAIT, async {
        let frame = receive.read_to_end(MAX_FRAME).await?;
        if frame == CHECK
            && receive.id().index() == 0
            && !callback && fresh.is_none() && network.uses_relay()
            && conn.side() == iroh::endpoint::Side::Server
        {
            send.write_all(CHECK).await?;
            send.finish()?;
            return Ok(());
        }
        let packet = decode::<Packet>(&frame)?;
        if let Some((parent,expected))=fresh {
            ensure!(matches!(&packet,Packet::Chat{scope,action:Action::Push(_)|Action::Saved(_)|Action::Read{..}|Action::Fetch{..}|Action::Typing(_),..} if *scope==expected)
                && parent.close_reason().is_none() && selected(conn)=="direct");
        }
        if conn.side() == iroh::endpoint::Side::Client {
            ensure!(
                callback == matches!(packet, Packet::Join(_)),
                "unexpected reverse request"
            );
        }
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
        let greeting = matches!(
            packet,
            Packet::Chat {
                action: Action::Hello,
                ..
            }
        );
        phase(match &packet {
            Packet::Chat { action: Action::Typing(_), .. } => "incoming_typing",
            Packet::Chat { action: Action::Fetch { .. }, .. } => "incoming_file",
            Packet::Join(_) => "incoming_join",
            Packet::Chat {
                action: Action::Hello,
                ..
            } => "incoming_hello",
            Packet::Chat {
                action: Action::Saved(_),
                ..
            } => "incoming_receipt",
            Packet::Chat {
                action: Action::Read { .. },
                ..
            } => "incoming_read",
            Packet::Chat {
                action: Action::Push(_),
                ..
            } => "incoming_message",
        });
        let (response, rx) = oneshot::channel();
        tx.send(RequestIn {
            fresh: fresh.map(|_|conn.stable_id()),
            link: fresh.map_or(conn,|(base,_)| base).clone(),
            packet,
            response,
        })
        .await
        .map_err(|_| anyhow::anyhow!("owner stopped"))?;
        let response = rx.await?;
        phase(if matches!(response, Response::Refused) {
            "owner_refused"
        } else {
            "owner_answered"
        });
        let bytes = postcard::to_allocvec(&response)?;
        ensure!(bytes.len() <= MAX_FRAME);
        // A superseded request may already have reached the owner. Its
        // caller can abandon just this stream. Don't retire the connection
        // or undo the owner's result on STOP_SENDING.
        if let Err(e) = send.write_all(&bytes).await {
            if matches!(e, iroh::endpoint::WriteError::Stopped(_)) {
                phase("reply_abandoned");
                return Ok(());
            }
            return Err(e.into());
        }
        send.finish()?;
        phase("reply_finished");
        // FIN retains the bytes for retransmission. Keep accepting a
        // follow-up stream on this connection while Ready is in flight.
        if !greeting && send.stopped().await?.is_some() {
            phase("reply_abandoned");
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
pub(super) async fn exchange(
    ep: Endpoint,
    network: Network,
    route: Route,
    link: Option<Connection>,
    packet: Packet,
    handover: bool,
) -> Result<(Connection, Response)> {
    match attempt(
        ep,
        network,
        route,
        link,
        packet,
        handover,
        Signals::default(),
    )
    .await?
    {
        Completion::Reply(pair) => Ok(pair),
        Completion::Primed(..) => anyhow::bail!("unexpected greeting"),
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Greeting {
    Background,
    Visible,
    Urgent,
}

impl Greeting {
    pub(super) fn for_view(visible: bool) -> Self {
        if visible {
            Self::Visible
        } else {
            Self::Background
        }
    }
}

#[derive(Default)]
pub(super) struct Signals {
    pub fresh: Option<Connection>,
    pub crossed: Option<oneshot::Receiver<Connection>>,
    pub recent: Option<SocketAddr>,
    pub priority: Option<tokio::sync::watch::Receiver<Greeting>>,
    pub stalled: Option<Standby>,
}

pub(super) struct Standby {
    pub notify: oneshot::Sender<Option<usize>>,
    pub incoming: Option<Connection>,
    // A user send overtook the first Hello. A QUIC handshake alone
    // hasn't demonstrated that the first stream works in both directions.
    pub awaiting_hello: bool,
}

const STALL: Duration = Duration::from_secs(2);

// A selected IP path may outlive the peer's Wi-Fi, just as a healthy relay
// WebSocket can outlive the peer. Arm only for an outstanding Internet Push.
fn standby_after(link: Option<&Connection>, handover: bool) -> Duration {
    if !handover
        && let Some(link) = link.filter(|c| c.close_reason().is_none())
        && let Some(path) = link.paths().iter().find(|p| p.is_selected())
    {
        return path
            .rtt()
            .saturating_mul(4)
            .clamp(Duration::from_secs(1), Duration::from_secs(3));
    }
    STALL
}

#[derive(Clone, Copy)]
enum Stage {
    Dial,
    Path,
    Open,
    Write,
    Read,
    Decode,
}

impl Stage {
    fn trace(self) {
        phase(match self {
            Self::Dial => "at_dial",
            Self::Path => "at_path_check",
            Self::Open => "at_stream_open",
            Self::Write => "at_request_write",
            Self::Read => "at_reply_read",
            Self::Decode => "at_reply_decode",
        });
    }
}

struct Request<'a> {
    ep: &'a Endpoint,
    recent: Option<SocketAddr>,
    network: Network,
    route: Route,
    bytes: &'a [u8],
    following: &'a [Vec<u8>],
}

// Never identify a connection outside this request. A stalled stream
// and a stalled dial need different recovery, including on the second leg.
struct PushLeg {
    trace: field::Trace,
    backup: bool,
    link: Option<Connection>,
    answered: bool,
}

impl PushLeg {
    fn new(trace: field::Trace, backup: bool) -> Self {
        Self {
            trace,
            backup,
            link: None,
            answered: false,
        }
    }

    fn opened(&mut self, c: &Connection) {
        if field::enabled() {
            self.link = Some(c.clone());
        }
    }
}

impl Drop for PushLeg {
    fn drop(&mut self) {
        if !field::enabled() {
            return;
        }
        let mut region = 0;
        let mut path = 0;
        let mut closed = false;
        if let Some(c) = &self.link {
            closed = c.close_reason().is_some();
            if let Some(p) = c.paths().iter().find(|p| p.is_selected()) {
                match p.remote_addr() {
                    iroh::TransportAddr::Ip(_) => path = 1,
                    iroh::TransportAddr::Relay(url) => {
                        path = 2;
                        region = field::region(url);
                    }
                    _ => {}
                }
            }
        }
        self.trace.record(
            "push_leg",
            &[
                self.backup.into(),
                self.link.is_some().into(),
                path,
                region,
                closed.into(),
                self.answered.into(),
            ],
        );
    }
}

pub(super) struct RelayRetries {
    routes: Vec<iroh::RelayUrl>,
    retried: bool,
}

impl RelayRetries {
    pub(super) fn new<'a>(
        urls: impl Iterator<Item = &'a iroh::RelayUrl>,
        excluded: Option<&iroh::RelayUrl>,
    ) -> Self {
        Self {
            routes: urls.filter(|url| Some(*url) != excluded).cloned().collect(),
            retried: false,
        }
    }

    pub(super) fn lost(&mut self, url: &iroh::RelayUrl) -> bool {
        let before = self.routes.len();
        self.routes.retain(|route| route != url);
        let left = self.routes.len();
        if left == before || left == 0 || (self.retried && left > 1) {
            return false;
        }
        self.retried = true;
        true
    }

    async fn next(
        &mut self,
        rx: &mut tokio::sync::broadcast::Receiver<iroh::RelayUrl>,
    ) -> Option<iroh::RelayUrl> {
        use tokio::sync::broadcast::error::RecvError;
        while self.routes.len() > 1 {
            match rx.recv().await {
                Ok(url) if self.lost(&url) => {
                    // Coalesce a burst of simultaneous failures.
                    while let Ok(other) = rx.try_recv() {
                        self.lost(&other);
                    }
                    return (!self.routes.is_empty()).then_some(url);
                }
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
        None
    }
}

fn other_relay(network: Network, c: &Connection) -> Option<iroh::RelayUrl> {
    let paths = c.paths();
    let path = paths.iter().find(|p| p.is_selected())?;
    let iroh::TransportAddr::Relay(url) = path.remote_addr() else {
        return None;
    };
    (relay_allowed(network, url)
        && network
            .relay_mode()
            .relay_map()
            .urls::<Vec<_>>()
            .iter()
            .any(|other| other != url))
    .then(|| url.clone())
}

impl Request<'_> {
    // QUIC can keep retransmitting an Initial whose response is pinned
    // to a broken relay. Race a new handshake on the first participating
    // relay failure and at most one more if only one candidate remains.
    // Keep earlier candidates eligible through the control reply.
    // Only the handshake or an empty echo competes here for a Push or
    // a Join. Never send another copy of a proposal or a third Push.
    async fn backup<T, F: Future<Output = Result<T>>>(
        &self,
        excluded: Option<iroh::RelayUrl>,
        check: impl Fn(Connection) -> F,
    ) -> Result<T> {
        if !self.route.ip.is_unspecified() || self.route.port != 1 {
            return check(connect(self.ep, self.network, self.route, false, None).await?).await;
        }
        let id = iroh::EndpointId::from_bytes(&self.route.endpoint)?;
        let addr = via_relays(id, self.network);
        let mut timeouts = self.ep.relay_timeouts();
        let mut retries = RelayRetries::new(addr.relay_urls(), excluded.as_ref());
        let pending = async {
            let conn = match excluded.clone() {
                Some(url) => alternative(self.ep, addr.clone(), ALPN, url).await,
                None => connect(self.ep, self.network, self.route, false, None).await,
            }?;
            check(conn).await
        };
        let redial = |lost| async {
            phase("relay_redial");
            let url = excluded.clone().unwrap_or(lost);
            let conn = alternative(self.ep, addr.clone(), ALPN, url).await?;
            check(conn).await
        };
        tokio::pin!(pending);
        let first = tokio::select! {
            biased;
            result = &mut pending => return result,
            lost = retries.next(&mut timeouts) => lost,
        };
        let Some(lost) = first else {
            return pending.await;
        };
        let racing = first_success(pending, redial(lost));
        tokio::pin!(racing);
        tokio::select! {
            biased;
            result = &mut racing => result,
            last = retries.next(&mut timeouts) => match last {
                Some(url) => first_success(racing, redial(url)).await,
                None => racing.await,
            },
        }
    }

    async fn check(c: Connection) -> Result<Connection> {
        let (mut send, mut receive) = c.open_bi().await?;
        send.write_all(CHECK).await?;
        send.finish()?;
        ensure!(receive.read_to_end(CHECK.len()).await? == CHECK);
        Ok(c)
    }

    // A Join is single use. Race only an empty-of-user-data stream,
    // and send the proposal once over the first responsive path.
    async fn joining(&self, stage: &mut Stage) -> Result<Completion> {
        let first = connect(self.ep, self.network, self.route, false, None).await?;
        let Some(url) = other_relay(self.network, &first) else {
            return self.on_link(first, None, stage).await;
        };
        *stage = Stage::Path;
        phase("join_parallel");
        let second = async {
            let conn = self.backup(Some(url), Self::check).await?;
            phase("join_alternative");
            Ok(conn)
        };
        let selected = first_success(Self::check(first.clone()), second).await?;
        self.on_link(selected, None, stage).await
    }

    async fn transmit(
        &self,
        link: Option<Connection>,
        handover: bool,
        priority: Option<tokio::sync::watch::Receiver<Greeting>>,
        stage: &mut Stage,
    ) -> Result<Completion> {
        let link = match link {
            Some(link) if link.close_reason().is_none() => link,
            _ => connect(self.ep, self.network, self.route, handover, self.recent).await?,
        };
        self.on_link(link, priority, stage).await
    }

    async fn on_link(
        &self,
        link: Connection,
        priority: Option<tokio::sync::watch::Receiver<Greeting>>,
        stage: &mut Stage,
    ) -> Result<Completion> {
        *stage = Stage::Path;
        let id = iroh::EndpointId::from_bytes(&self.route.endpoint)?;
        ensure!(
            link.alpn() == ALPN && link.remote_id() == id,
            "wrong connection"
        );
        ensure!(
            matches_route(self.network, &link, self.route),
            "unexpected path"
        );
        phase(selected(&link));
        if !self.following.is_empty() {
            *stage = Stage::Read;
            let part = |index: usize| {
                let link = link.clone();
                async move {
                    let Some(bytes) = self.following.get(index) else {
                        return Ok(None);
                    };
                    let (mut send, mut recv) = link.open_bi().await?;
                    send.write_all(bytes).await?;
                    send.finish()?;
                    Ok::<_, anyhow::Error>(Some(decode::<Response>(
                        &recv.read_to_end(MAX_FRAME).await?,
                    )?))
                }
            };
            let (mut first, b, c, d) = tokio::try_join!(
                self.single(link.clone(), priority, stage),
                part(0),
                part(1),
                part(2)
            )?;
            if let Completion::Reply((
                _,
                Response::Chat {
                    signature,
                    reply: Reply::Part(data),
                },
            )) = &mut first
            {
                for response in [b, c, d].into_iter().flatten() {
                    match response {
                        Response::Chat {
                            signature: other,
                            reply: Reply::Part(bytes),
                        } if other == *signature => {
                            ensure!(
                                data.len().is_multiple_of(sqlcipher::PART)
                                    && bytes.len() <= sqlcipher::PART
                            );
                            data.extend(bytes);
                        }
                        _ => anyhow::bail!("missing file part"),
                    }
                }
            }
            return Ok(first);
        }
        self.single(link, priority, stage).await
    }

    async fn single(
        &self,
        link: Connection,
        priority: Option<tokio::sync::watch::Receiver<Greeting>>,
        stage: &mut Stage,
    ) -> Result<Completion> {
        *stage = Stage::Open;
        let (mut send, mut recv) = link.open_bi().await?;
        *stage = Stage::Write;
        send.write_all(self.bytes).await?;
        send.finish()?;
        phase("request_finished");
        *stage = Stage::Read;
        let bytes = if let Some(mut priority) = priority {
            // Observe transport ACK independently of the application reply.
            // This branch never completes or delays a reply or urgent work.
            let observe = async {
                phase(match send.stopped().await {
                    Ok(None) => "greeting_stream_acked",
                    Ok(Some(_)) => "greeting_stream_stopped",
                    Err(_) => "greeting_stream_lost",
                });
                std::future::pending::<()>().await
            };
            tokio::select! {
                biased;
                () = observe, if trace_start().is_some() => unreachable!(),
                bytes = recv.read_to_end(MAX_FRAME) => bytes?,
                urgent = priority.wait_for(|q| *q == Greeting::Urgent) => {
                    drop(urgent?);
                    phase("greeting_yielded");
                    return Ok(Completion::Primed(link, recv));
                }
            }
        } else {
            recv.read_to_end(MAX_FRAME).await?
        };
        *stage = Stage::Decode;
        let response = decode(&bytes)?;
        phase("reply_received");
        *stage = Stage::Path;
        ensure!(
            matches_route(self.network, &link, self.route),
            "unexpected path"
        );
        Ok(Completion::Reply((link, response)))
    }

    // A completed QUIC dial doesn't imply the first stream has reached
    // Kilogram. Give the *whole* greeting a single alternative. Both use
    // the same Hello, with no text, pairing, receipt or read operation.
    async fn greet(
        &self,
        link: Option<Connection>,
        handover: bool,
        mut interest: tokio::sync::watch::Receiver<Greeting>,
        stage: &mut Stage,
    ) -> Result<Completion> {
        let start = Instant::now();
        // The original remains eligible even if
        // the second dial fails, or if work arrives while both are running.
        let (opened, path) = oneshot::channel();
        let primary_interest = interest.clone();
        let primary = async move {
            let conn = match link {
                Some(c) if c.close_reason().is_none() => c,
                _ => connect(self.ep, self.network, self.route, false, self.recent).await?,
            };
            let _ = opened.send(conn.clone());
            self.on_link(conn, Some(primary_interest), stage).await
        };
        tokio::pin!(primary);
        let mut view = interest.clone();
        let parallel = async {
            // Only a visible, already paired conversation gets a second
            // relay greeting. Do not spend a dial for a direct, background
            // or single-relay path. Urgent work keeps its existing priority.
            if let Ok(conn) = path.await
                && view.wait_for(|v| *v == Greeting::Visible).await.is_ok()
                && conn.close_reason().is_none()
                && self.route.ip.is_unspecified()
                && self.route.port == 1
                && let Some(url) = other_relay(self.network, &conn)
            {
                return url;
            }
            std::future::pending().await
        };
        let ready = async {
            loop {
                if interest
                    .wait_for(|v| *v != Greeting::Background)
                    .await
                    .is_err()
                {
                    return std::future::pending().await;
                }
                tokio::time::sleep_until((start + STALL).into()).await;
                if *interest.borrow() != Greeting::Background {
                    return;
                }
            }
        };
        let excluded = tokio::select! {
            biased;
            result = &mut primary => return result,
            url = parallel => {phase("greeting_parallel"); Some(url)},
            () = ready => {phase("greeting_stalled"); None},
            _ = relay_edge(self.ep, start), if handover => {phase("greeting_relay_ready"); None},
        };
        if excluded.is_none() && start.elapsed() > WAIT - Duration::from_secs(1) {
            return primary.await;
        }
        // A recent IP hint is deliberately single use. All endpoint,
        // route and application checks still run on the winning response.
        phase("greeting_fallback");
        let fresh = async {
            let result = self
                .backup(excluded, |conn| {
                    let view = interest.clone();
                    async move {
                        #[cfg(debug_assertions)]
                        super::wire_trace::watch(&conn);
                        let mut next = Stage::Dial;
                        self.on_link(conn, Some(view), &mut next).await
                    }
                })
                .await;
            if result.is_ok() {
                phase("greeting_fallback_reply");
            } else {
                phase("greeting_fallback_failed");
            }
            result
        };
        first_success(primary, fresh).await
    }

    async fn recover_push(
        &self,
        link: Option<Connection>,
        after: Duration,
        stalled: Standby,
        trace: field::Trace,
        stage: &mut Stage,
    ) -> Result<Completion> {
        // Only a Push can enter here. Keep its exact encoded original and
        // a single overall deadline even if both peers see both streams.
        let cold = link.is_none() || stalled.awaiting_hello;
        let (opened, mut path) = oneshot::channel();
        let primary = async {
            let mut leg = PushLeg::new(trace, false);
            let conn = match link {
                Some(c) if c.close_reason().is_none() => c,
                _ => connect(self.ep, self.network, self.route, false, self.recent).await?,
            };
            leg.opened(&conn);
            let _ = opened.send(conn.clone());
            let result = self.on_link(conn, None, stage).await;
            leg.answered = result.is_ok();
            result
        };
        tokio::pin!(primary);
        let incoming = stalled
            .incoming
            .filter(|c| c.close_reason().is_none() && matches_route(self.network, c, self.route));
        let delay = tokio::time::sleep(after);
        tokio::pin!(delay);
        let mut excluded = None;
        let mut failed = false;
        // Don't cancel a possible reply when the second handshake succeeds.
        // On cold relay starts, like a visible Hello, use the other relay
        // immediately. A working direct connection never pays for a race.
        let mut waiting = true;
        loop {
            tokio::select! {
                biased;
                result = &mut primary => {
                    if result.is_ok() || incoming.is_none() {
                        return result;
                    }
                    failed = true;
                    trace.mark("push_primary_lost");
                    break;
                }
                ready = &mut path, if waiting => {
                    waiting = false;
                    if let Ok(c) = ready {
                        excluded = other_relay(self.network, &c);
                        if cold && excluded.is_some() {
                            trace.mark("push_parallel");
                            break;
                        }
                    }
                }
                () = &mut delay => {
                    phase("peer_stalled");
                    break;
                }
            }
        }
        let mut next = Stage::Dial;
        let backup = async {
            let mut leg = PushLeg::new(trace, true);
            let fresh = if let Some(conn) = incoming.filter(|c| c.close_reason().is_none()) {
                let _ = stalled.notify.send(Some(conn.stable_id()));
                trace.mark("standby_return");
                conn
            } else {
                let _ = stalled.notify.send(None);
                phase("standby_dial");
                // The primary already carries the Push. When it inherited
                // an unanswered Hello, validate the extra relay stream before
                // spending the one replay. A handshake alone can get through
                // while both the first request and subsequent pings stall.
                let dial = self
                    .backup(excluded, |c| async move {
                        if stalled.awaiting_hello && selected(&c) == "relay" {
                            Self::check(c).await
                        } else {
                            Ok(c)
                        }
                    })
                    .await;
                dial.inspect_err(|_| phase("standby_failed"))?
            };
            leg.opened(&fresh);
            phase("standby_selected");
            let result = self.on_link(fresh, None, &mut next).await;
            leg.answered = result.is_ok();
            result
        };
        if failed {
            backup.await
        } else {
            first_success(primary, backup).await
        }
    }
}

pub(super) async fn attempt(
    ep: Endpoint,
    network: Network,
    route: Route,
    link: Option<Connection>,
    packet: Packet,
    handover: bool,
    signals: Signals,
) -> Result<Completion> {
    let Signals {
        fresh,
        crossed,
        priority,
        stalled,
        recent,
    } = signals;
    let push = matches!(
        packet,
        Packet::Chat {
            action: Action::Push(_),
            ..
        }
    );
    ensure!(
        priority.is_none()
            || matches!(
                packet,
                Packet::Chat {
                    action: Action::Hello,
                    ..
                }
            )
    );
    // Each part is an ordinary bounded request, including over a relay.
    // The local window length is never controlled by the remote endpoint.
    let mut following = Vec::new();
    if let Packet::Chat {
        scope,
        signature,
        action: Action::Fetch {
            token,
            part,
            window,
        },
    } = &packet
    {
        ensure!(*window <= 4);
        for offset in 1..*window {
            following.push(postcard::to_allocvec(&Packet::Chat {
                scope: *scope,
                signature: signature.clone(),
                action: Action::Fetch {
                    token: *token,
                    part: part.checked_add(offset.into()).context("part index")?,
                    window: 0,
                },
            })?);
        }
    }
    let bytes = postcard::to_allocvec(&packet)?;
    ensure!(bytes.len() <= MAX_FRAME, "oversize packet");
    let request = Request {
        ep: &ep,
        recent,
        network,
        route,
        bytes: &bytes,
        following: &following,
    };
    let mut stage = Stage::Dial;
    let trace = match &packet {
        Packet::Chat { scope, .. } => field::Trace::peer(scope),
        Packet::Join(_) => field::Trace::default(),
    };
    let greeting = matches!(
        &packet,
        Packet::Chat {
            action: Action::Hello,
            ..
        }
    );
    let joining = matches!(&packet, Packet::Join(_));
    let started = Instant::now();
    if greeting || joining {
        trace.record(
            if joining { "join_start" } else { "hello_start" },
            &[
                handover.into(),
                link.is_some().into(),
                recent.is_some().into(),
            ],
        );
    }
    let result = timeout(WAIT, async {
        if let (Some(direct), Some(parent)) = (fresh, link.as_ref())
            && priority.is_none()
            && !handover
            && network.uses_relay()
            && matches!(
                packet,
                Packet::Chat {
                    action: Action::Push(_)
                        | Action::Saved(_)
                        | Action::Read { .. }
                        | Action::Fetch { .. }
                        | Action::Typing(_),
                    ..
                }
            )
            && parent.close_reason().is_none()
            && selected(parent) == "relay"
            && direct.close_reason().is_none()
            && selected(&direct) == "direct"
        {
            // Only replayable work. A lost reply can mean the peer already
            // applied the envelope. Reuse exactly the same bytes and deadline.
            phase("fresh_send");
            let budget = standby_after(Some(&direct), false);
            if let Ok(Ok(Completion::Reply((_, reply)))) =
                timeout(budget, request.on_link(direct.clone(), None, &mut stage)).await
            {
                return Ok(Completion::Reply((parent.clone(), reply)));
            }
            phase("fresh_fallback");
            trace.mark("fresh_fallback");
            direct.close(0u32.into(), b"retry via parent");
        }
        if joining && network.uses_relay() && link.is_none() {
            request.joining(&mut stage).await
        } else if let Some(tx) = stalled {
            ensure!(push && network.uses_relay());
            let after = standby_after(link.as_ref(), handover);
            request
                .recover_push(link, after, tx, trace, &mut stage)
                .await
        } else if network.uses_relay()
            && let Some(interest) = priority
        {
            let start = tokio::time::Instant::now();
            let original = link.as_ref().map(|c| c.stable_id());
            let normal = request.greet(link, handover, interest, &mut stage);
            let Some(rx) = crossed else {
                return normal.await;
            };
            // Both peers may be probing at once. Do not cancel either
            // merely because an incoming Hello arrived. A fresh server
            // connection must complete our own request in reverse too.
            tokio::pin!(normal);
            let incoming = tokio::select! {
                biased;
                result = &mut normal => return result,
                candidate = async {
                    let incoming = rx.await.ok()?;
                    tokio::time::sleep_until(start + STALL).await;
                    Some(incoming)
                } => candidate,
            };
            let Some(incoming) = incoming.filter(|c| {
                c.side() == iroh::endpoint::Side::Server
                    && Some(c.stable_id()) != original
                    && c.close_reason().is_none()
            }) else {
                return normal.await;
            };
            phase("probe_reverse");
            let mut other = Stage::Path;
            let reverse = async {
                let result = request.on_link(incoming, None, &mut other).await?;
                ensure!(
                    matches!(
                        result,
                        Completion::Reply((
                            _,
                            Response::Chat {
                                reply: Reply::Ready,
                                ..
                            }
                        ))
                    ),
                    "reverse probe refused"
                );
                phase("probe_reverse_reply");
                Ok(result)
            };
            first_success(normal, reverse).await
        } else {
            request.transmit(link, handover, priority, &mut stage).await
        }
    })
    .await;
    if field::enabled() {
        let duration = started.elapsed().as_millis() as u64;
        let status = match &result {
            Err(_) => "exchange_timeout",
            Ok(Err(_)) => "exchange_error",
            Ok(Ok(Completion::Reply((_, Response::Refused)))) => "exchange_refused",
            Ok(Ok(Completion::Primed(..))) => "exchange_yielded",
            _ => "exchange_reply",
        };
        let failed = matches!(
            status,
            "exchange_timeout" | "exchange_error" | "exchange_refused"
        );
        if greeting || joining || failed || push {
            let operation = if joining {
                1
            } else if greeting {
                2
            } else if push {
                3
            } else {
                4
            };
            let at = match stage {
                Stage::Dial => 1,
                Stage::Path => 2,
                Stage::Open => 3,
                Stage::Write => 4,
                Stage::Read => 5,
                Stage::Decode => 6,
            };
            trace.record(status, &[operation, at, duration]);
            if greeting || joining || failed {
                trace.network(&ep);
            }
        }
    }
    if !matches!(result, Ok(Ok(_))) {
        stage.trace();
        phase(if result.is_err() {
            "exchange_deadline"
        } else {
            "transport_error"
        });
    }
    result?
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
                    ensure!(selected(&link) == "direct");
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
