//! Bounded direct opportunities on new sockets, scoped to one authenticated
//! conversation. The parent stays available for normal traffic throughout.
use super::*;
use iroh::endpoint::WeakConnectionHandle;
use iroh::{
    EndpointAddr, TransportAddr,
    endpoint::{IncomingAddr, Side, StunConflict, StunReply},
};
use std::net::{SocketAddr, SocketAddrV4};
use std::sync::{Arc, OnceLock};
use tokio::time::timeout;
use transport::WAIT;

const OFFER: &[u8] = b"KG/udp/3";

// Local to the contact and the current network. Convert to parent roles
// only on the wire: a later reconnect can reverse the QUIC roles.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Preference {
    peer: iroh::EndpointId,
    local_first: bool,
}

impl Preference {
    pub(super) fn new(base: &Connection, local_first: bool) -> Self {
        Self {
            peer: base.remote_id(),
            local_first,
        }
    }

    fn encode(hint: Option<Self>, base: &Connection) -> u8 {
        match hint.filter(|h| h.peer == base.remote_id()) {
            None => 0,
            Some(h) if h.local_first == (base.side() == Side::Server) => 1,
            Some(_) => 2,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Adaptive(Option<Preference>),
    #[cfg(all(test, feature = "direct-tests"))]
    LoseResult(u8),
    #[cfg(feature = "direct-diagnostics")]
    Race,
    // Controlled comparisons only. Both endpoints still send Initials,
    // but just one accepts, reproducing the original role restriction.
    #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
    ServerOnly,
    #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
    ClientOnly,
    ServerFirst,
    ClientFirst,
    #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
    ObserveBoth,
}

impl Mode {
    fn listens(self, _server: bool) -> bool {
        match self {
            #[cfg(all(test, feature = "direct-tests"))]
            Self::LoseResult(_) => unreachable!(),
            Self::ServerFirst | Self::ClientFirst => true,
            Self::Adaptive(_) => unreachable!("order not negotiated"),
            #[cfg(feature = "direct-diagnostics")]
            Self::Race => true,
            #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
            Self::ServerOnly => !_server,
            #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
            Self::ClientOnly => _server,
            #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
            Self::ObserveBoth => true,
        }
    }

    fn starts_first(self, server: bool) -> Option<bool> {
        match self {
            #[cfg(all(test, feature = "direct-tests"))]
            Self::LoseResult(_) => unreachable!(),
            Self::Adaptive(_) => unreachable!("order not negotiated"),
            Self::ServerFirst => Some(server),
            Self::ClientFirst => Some(!server),
            // Hold the opening order constant when isolating which QUIC
            // connection can be used after the exchange has started.
            #[cfg(feature = "direct-diagnostics")]
            Self::ServerOnly | Self::ClientOnly => Some(!server),
            #[cfg(feature = "direct-diagnostics")]
            Self::Race | Self::ObserveBoth => None,
        }
    }
}

// Only the owner holds the receiver. Dropping it cancels even a pending
// DNS lookup or stream read. Retain the spent slot until its parent changes.
pub(super) struct Trial {
    parent: WeakConnectionHandle,
    direct: Arc<OnceLock<(WeakConnectionHandle, Preference)>>,
    events: mpsc::Receiver<()>,
    ended: bool,
}

impl Trial {
    pub fn pending(&self) -> bool {
        !self.events.is_closed() && self.direct.get().is_none()
    }

    pub fn parent(&self) -> Option<Connection> {
        self.parent
            .upgrade()
            .filter(|c| c.close_reason().is_none() && transport::selected(c) == "relay")
    }

    pub fn selected(&self) -> Option<Connection> {
        if self.events.is_closed() {
            return None;
        }
        self.direct
            .get()?
            .0
            .upgrade()
            .filter(|c| c.close_reason().is_none() && transport::selected(c) == "direct")
    }

    pub fn preference(&self) -> Option<Preference> {
        self.direct.get().map(|(_, hint)| *hint)
    }

    pub fn poll(&mut self, cx: &mut std::task::Context<'_>) -> bool {
        if self.ended {
            return false;
        }
        let mut changed = false;
        while let std::task::Poll::Ready(next) = self.events.poll_recv(cx) {
            changed = true;
            if next.is_none() {
                self.ended = true;
                break;
            }
        }
        changed
    }

    pub fn start(
        ep: &Endpoint,
        base: &Connection,
        net: Network,
        crossed: bool,
        tasks: &mut JoinSet<()>,
        (scope, incoming): (Id, &mpsc::Sender<RequestIn>),
        preferred: Option<Preference>,
    ) -> Self {
        let (tx, events) = mpsc::channel(1);
        let trial = Self {
            parent: base.weak_handle(),
            direct: Arc::default(),
            events,
            ended: false,
        };
        let (weak, direct, ep, incoming) = (
            trial.parent.clone(),
            trial.direct.clone(),
            ep.clone(),
            incoming.clone(),
        );
        let server = base.side() == Side::Server;
        tasks.spawn(async move {
            let trial = field::Trace::trial(&scope);
            trial.record("trial", &[server.into(), crossed.into(), preferred.is_some().into()]);
            trial.network(&ep);
            let log = |tag: &'static str| {
                trial.mark(tag);
                phase(tag);
            };
            let work = async {
                // Give reverse QNT a full RTT-scaled burst. A slow reverse
                // handshake may still upgrade the parent while the separate
                // socket negotiates. Never detach either from its trial.
                let (started, retry) = tokio::sync::oneshot::channel();
                let mut reverse = Box::pin(reciprocal::probe(&ep, weak.clone(), net, crossed, Some(started), log));
                let next = async {
                    if let Ok(burst) = retry.await {
                        tokio::time::sleep(burst).await;
                    }
                };
                let mut pending = tokio::select! {
                    biased;
                    _ = &mut reverse => false,
                    _ = next => true,
                };
                let Some(parent) = weak.upgrade() else { return };
                trial.connection(&parent);
                if pending {
                    log("reciprocal_overlap");
                }
                let negotiate = run(&ep, &parent, net, Mode::Adaptive(preferred), log);
                tokio::pin!(negotiate);
                let path = tokio::select! {
                    biased;
                    _ = &mut reverse, if pending => {
                        pending = false;
                        if transport::selected(&parent) != "relay" || parent.close_reason().is_some() {
                            return;
                        }
                        negotiate.await
                    }
                    path = &mut negotiate => path,
                };
                let Some(path) = path else {
                    if pending { reverse.await; }
                    trial.network(&ep);
                    return;
                };
                drop(reverse);
                let Some(order) = path.order else { return };
                if direct.set((path.link.weak_handle(), order)).is_err() || tx.try_send(()).is_err()
                {
                    return;
                }
                tokio::select! {
                    _=parent.closed()=>trial.mark("trial_parent_closed"),
                    _=path.socket.closed()=>trial.mark("trial_socket_closed"),
                    _=path.link.closed()=>trial.mark("trial_link_closed"),
                    _=transport::serve_fresh(&path.link,&parent,scope,net,&incoming)=>trial.mark("trial_serve_ended"),
                }
            };
            tokio::select! {
                biased;
                _=tx.closed()=>trial.mark("trial_cancelled"),
                _=work=>trial.mark("trial_ended"),
            }
        });
        trial
    }
}

fn lab(_net: Network) -> bool {
    #[cfg(all(test, feature = "direct-tests"))]
    if _net.relay_port.is_some() {
        return true;
    }
    false
}

fn valid(a: SocketAddrV4, net: Network) -> bool {
    a.port() >= 1024
        && if lab(net) {
            a.ip().is_loopback()
        } else {
            mapping::public(*a.ip())
        }
}

#[test]
fn direct_fresh_candidate_requires_public_address() -> Result<()> {
    let net = Network::internet();
    for rejected in [
        "10.1.1.1:5000",
        "127.0.0.1:31000",
        "224.2.3.4:1024",
        "1.1.1.1:53",
        "100.64.1.2:40000",
        "169.254.1.2:8080",
        "192.0.2.1:1234",
    ] {
        ensure!(!valid(rejected.parse()?, net));
    }
    ensure!(valid("1.1.1.1:22000".parse()?, net));
    Ok(())
}

async fn observe(
    ep: &Endpoint,
    net: Network,
    trace: &mut impl FnMut(&'static str),
) -> Option<SocketAddrV4> {
    if lab(net) {
        return Some(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            ep.bound_sockets()[0].port(),
        ));
    }
    observe_pair(net, trace, |host| mapping::binding(ep, host)).await
}

const STUN_A: &str = "stun.cloudflare.com";
const STUN_B: &str = "global.stun.twilio.com";

async fn observe_pair<F>(
    net: Network,
    trace: &mut impl FnMut(&'static str),
    request: impl Fn(&'static str) -> F,
) -> Option<SocketAddrV4>
where
    F: Future<Output = Option<(SocketAddrV4, StunReply)>>,
{
    let (mut a, mut b) = tokio::join!(request(STUN_A), request(STUN_B));
    // Keep an actual response from this socket. Retry only an absent
    // counterpart once with a new transaction ID. Never shop for agreement
    // after receiving two different observations.
    match (a.is_some(), b.is_some()) {
        (false, true) => {
            trace("fresh_stun_retry_a");
            a = request(STUN_A).await;
        }
        (true, false) => {
            trace("fresh_stun_retry_b");
            b = request(STUN_B).await;
        }
        (false, false) => trace("fresh_stun_both_missing"),
        (true, true) => {}
    }
    let (Some(a), Some(b)) = (a, b) else {
        trace("fresh_stun_missing");
        return None;
    };
    match StunReply::compare(a, b) {
        Ok(addr) if valid(addr, net) => {
            trace("fresh_stun_agree");
            Some(addr)
        }
        result => {
            trace(match result {
                Err(StunConflict::Ip) => "fresh_stun_ip",
                Err(StunConflict::Port) => "fresh_stun_port",
                Err(StunConflict::IpAndPort) => "fresh_stun_both",
                Err(StunConflict::SameNetwork) => "fresh_stun_overlap",
                _ => "fresh_stun_invalid",
            });
            None
        }
    }
}

#[test]
fn direct_fresh_retries_only_missing_stun() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let mapped: SocketAddrV4 = "1.1.1.1:56000".parse()?;
    let servers: [SocketAddrV4; 2] = ["8.8.8.8:3478".parse()?, "9.9.9.9:3478".parse()?];
    for (misses, conflict, expected, success) in [
        ([0, 0], false, [1, 1], true),
        ([1, 0], false, [2, 1], true),
        ([0, 1], false, [1, 2], true),
        ([0, 2], false, [1, 2], false),
        ([1, 1], false, [1, 1], false),
        ([0, 0], true, [1, 1], false),
        ([1, 0], true, [2, 1], false),
    ] {
        let calls = std::cell::Cell::new([0, 0]);
        let mut log = Vec::new();
        let value = runtime.block_on(observe_pair(
            Network::internet(),
            &mut |m| log.push(m),
            |host| {
                let i = usize::from(host == STUN_B);
                let mut n = calls.get();
                n[i] += 1;
                calls.set(n);
                let mut reply = StunReply::default();
                let mut addr = mapped;
                if i == 1 && conflict {
                    addr.set_port(mapped.port() + 1)
                }
                reply.mapped = Some(addr);
                std::future::ready((n[i] > misses[i]).then_some((servers[i], reply)))
            },
        ));
        ensure!(calls.get() == expected && value == success.then_some(mapped));
        ensure!(log.contains(&"fresh_stun_port") == conflict);
    }
    Ok(())
}

struct Round<'a> {
    socket: &'a Endpoint,
    parent: &'a Connection,
    remote: SocketAddrV4,
    challenge: [u8; 16],
    peer: [u8; 16],
    mode: Mode,
    before: (u64, u64),
}

// Sample after STUN and before announcing this port. Keep even a timed-out
// trial observable, without recording addresses or datagram contents.
fn counters(ep: &Endpoint) -> (u64, u64) {
    let m = &ep.metrics().socket;
    (m.send_ipv4.get(), m.recv_data_ipv4.get())
}

struct Observe<'a, F: Fn(&'static str)>(&'a Round<'a>, &'a F);

impl<F: Fn(&'static str)> Drop for Observe<'_, F> {
    fn drop(&mut self) {
        let (tx, rx) = counters(self.0.socket);
        (self.1)(if tx > self.0.before.0 {
            "fresh_tx"
        } else {
            "fresh_no_tx"
        });
        (self.1)(if rx > self.0.before.1 {
            "fresh_rx"
        } else {
            "fresh_no_rx"
        });
    }
}

impl Round<'_> {
    fn leader(&self) -> bool {
        self.parent.side() == Side::Server
    }

    async fn accept(&self, trace: &impl Fn(&'static str)) -> Result<Connection> {
        let mut reported = false;
        loop {
            let incoming = self.socket.accept().await.context("socket closed")?;
            if matches!(incoming.remote_addr(),IncomingAddr::Ip(SocketAddr::V4(a)) if a==self.remote)
            {
                trace("fresh_initial");
                if !self.mode.listens(self.leader()) {
                    // This is the opportunity the previous dial-only side
                    // left in the accept queue. Do not send a refusal.
                    trace("fresh_initial_held");
                    std::future::pending::<()>().await;
                }
                return Ok(incoming.await?);
            }
            if !reported {
                trace(match incoming.remote_addr() {
                    IncomingAddr::Ip(SocketAddr::V4(a)) if a.ip() == self.remote.ip() => {
                        "fresh_initial_other_port"
                    }
                    _ => "fresh_initial_other_ip",
                });
                reported = true;
            }
            incoming.ignore();
        }
    }

    // The original server coordinates both candidates. It sends a proof
    // first on each authenticated link. Its peer must verify and answer
    // on that same link before the coordinator can choose it.
    async fn candidate(
        &self,
        link: Connection,
        trace: &impl Fn(&'static str),
    ) -> Result<Connection> {
        let outbound = link.side() == Side::Client;
        ensure!(link.remote_id() == self.parent.remote_id() && link.alpn() == self.parent.alpn());
        ensure!(
            link.paths()
                .iter()
                .any(|p| p.is_selected()
                    && p.remote_addr() == &TransportAddr::Ip(self.remote.into()))
        );
        trace(if outbound {
            "fresh_out_quic"
        } else {
            "fresh_in_quic"
        });
        let direction = if self.leader() == outbound { 1 } else { 2 };
        let send = async {
            let mut proof = link.open_uni().await?;
            proof.write_all(&[direction]).await?;
            proof.write_all(&self.peer).await?;
            proof.finish()?;
            Ok::<_, anyhow::Error>(())
        };
        let check = async {
            let proof = link.accept_uni().await?.read_to_end(17).await?;
            ensure!(proof.len() == 17 && proof[0] == direction && proof[1..] == self.challenge);
            Ok::<_, anyhow::Error>(())
        };
        if self.leader() {
            send.await?;
            check.await?;
        } else {
            check.await?;
            send.await?;
        }
        trace(if outbound {
            "fresh_out_proof"
        } else {
            "fresh_in_proof"
        });
        if !self.leader() {
            // Do not race independently: opposite local winners can strand
            // both peers. Wait for the coordinator on the winning QUIC link.
            ensure!(link.accept_uni().await?.read_to_end(2).await? == [3, direction]);
        }
        Ok(link)
    }

    async fn connect(
        &self,
        started: Option<iroh::endpoint::Connecting>,
        trace: impl Fn(&'static str),
    ) -> Result<Connection> {
        let _observe = Observe(self, &trace);
        let dial = async {
            if let Some(connecting) = started {
                return self.candidate(connecting.await?, &trace).await;
            }
            trace("fresh_dial");
            let addr = EndpointAddr::from_parts(
                self.parent.remote_id(),
                [TransportAddr::Ip(self.remote.into())],
            );
            let link = self.socket.connect(addr, self.parent.alpn()).await?;
            self.candidate(link, &trace).await
        };
        let accept = async {
            let link = self.accept(&trace).await?;
            self.candidate(link, &trace).await
        };
        let dial = async { dial.await.inspect_err(|_| trace("fresh_out_failed")) };
        let accept = async { accept.await.inspect_err(|_| trace("fresh_in_failed")) };
        let choose = async {
            #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
            if self.mode == Mode::ObserveBoth && self.leader() {
                // Measurement only. Allow both handshakes on the same pair
                // of ports to finish, including the normally cancelled one.
                let (outbound, incoming) = tokio::join!(timeout(WAIT, dial), timeout(WAIT, accept));
                return outbound
                    .ok()
                    .and_then(Result::ok)
                    .or_else(|| incoming.ok().and_then(Result::ok))
                    .context("neither direction verified");
            }
            transport::first_success(dial, accept).await
        };
        let link = choose.await?;
        let original = self.leader() == (link.side() == Side::Client);
        if self.leader() {
            let mut selected = link.open_uni().await?;
            selected
                .write_all(&[3, if original { 1 } else { 2 }])
                .await?;
            selected.finish()?;
        }
        trace(if original {
            "fresh_server_won"
        } else {
            "fresh_client_won"
        });
        Ok(link)
    }
}

pub(super) struct Path {
    pub link: Connection,
    pub socket: Endpoint,
    pub order: Option<Preference>,
}

impl Drop for Path {
    fn drop(&mut self) {
        self.link.close(0u32.into(), b"trial ended");
    }
}

struct Control {
    tx: iroh::endpoint::SendStream,
    rx: iroh::endpoint::RecvStream,
    previous_port: Option<u16>,
    #[cfg(all(test, feature = "direct-tests"))]
    lose_results: u8,
}

// Leave room for the first two QUIC retransmissions as well as a slow
// relay's start signal. A successful exchange never waits for this timer.
fn first_window(base: &Connection) -> Duration {
    let paths = base.paths();
    let Some(path) = paths.iter().find(|p| p.is_selected()) else {
        return WAIT;
    };
    path.stats()
        .rtt
        .saturating_mul(8)
        .clamp(Duration::from_millis(333) * 6, WAIT)
}

// Use one ordered stream each way on the authenticated parent. No address
// comes from an invitation, unauthenticated datagram or arbitrary hostname.
async fn negotiate(
    ep: &Endpoint,
    base: &Connection,
    net: Network,
    mode: Mode,
    trace: &mut impl FnMut(&'static str),
) -> Result<Path> {
    let server = base.side() == Side::Server;
    let hint = match mode {
        Mode::Adaptive(h) => Preference::encode(h, base),
        #[cfg(all(test, feature = "direct-tests"))]
        Mode::LoseResult(_) => 0,
        _ => 3, // single controlled probe
    };
    let mut tx = base.open_uni().await?;
    if server {
        trace("fresh_offer");
        tx.write_all(OFFER).await?;
        tx.write_all(&[hint]).await?;
    }
    trace("fresh_wait_offer");
    let mut rx = base.accept_uni().await?;
    trace("fresh_control_stream");
    let mut magic = [0; OFFER.len()];
    rx.read_exact(&mut magic)
        .await
        .inspect_err(|_| trace("fresh_control_incomplete"))?;
    ensure!(magic == OFFER);
    let mut other = [0];
    rx.read_exact(&mut other).await?;
    ensure!(other[0] <= 3 && (hint == 3) == (other[0] == 3));
    if !server {
        tx.write_all(OFFER).await?;
        tx.write_all(&[hint]).await?;
    }
    let mut control = Control {
        tx,
        rx,
        previous_port: None,
        #[cfg(all(test, feature = "direct-tests"))]
        lose_results: if let Mode::LoseResult(n) = mode { n } else { 0 },
    };
    let (first, reverse) = if hint == 3 {
        (mode, None)
    } else {
        // A network change on either side invalidates the remembered order.
        // Start with the side which dialed the parent when there is no match.
        let remembered = hint != 0 && other == [hint];
        trace(if remembered {
            "fresh_order_reused"
        } else {
            "fresh_order_default"
        });
        if remembered && hint == 1 {
            (Mode::ServerFirst, Some(Mode::ClientFirst))
        } else {
            (Mode::ClientFirst, Some(Mode::ServerFirst))
        }
    };
    let window = if reverse.is_some() {
        first_window(base)
    } else {
        WAIT * 2
    };
    let first = Box::pin(try_order(ep, base, net, first, window, &mut control, trace)).await?;
    let path = match (first, reverse) {
        (Some(path), _) => path,
        (None, Some(second)) => {
            trace("fresh_order_reversed");
            Box::pin(try_order(ep, base, net, second, WAIT, &mut control, trace))
                .await?
                .context("both orders failed")?
        }
        _ => anyhow::bail!("probe failed"),
    };
    control.tx.finish()?;
    ensure!(control.rx.read_to_end(0).await?.is_empty());
    ensure!(
        transport::selected(&path.link) == "direct"
            && path.link.close_reason().is_none()
            && base.close_reason().is_none()
            && transport::selected(base) == "relay"
    );
    trace("fresh_confirmed");
    Ok(path)
}

async fn try_order(
    ep: &Endpoint,
    base: &Connection,
    net: Network,
    mode: Mode,
    window: Duration,
    control: &mut Control,
    trace: &mut impl FnMut(&'static str),
) -> Result<Option<Path>> {
    let server = base.side() == Side::Server;
    let (tx, rx) = (&mut control.tx, &mut control.rx);
    ensure!(transport::selected(base) == "relay");
    let ip = if lab(net) {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    let socket = transport::builder(ep.secret_key().clone(), base.alpn())
        .clear_ip_transports()
        .clear_relay_transports()
        .bind_addr((ip, 0))?
        .net_report_config(iroh::endpoint::NetReportConfig::minimal())
        .bind()
        .await?;
    let bound = socket.bound_sockets();
    ensure!(bound.len() == 1 && bound[0].is_ipv4() && bound[0].port() >= 1024);
    ensure!(control.previous_port.replace(bound[0].port()) != Some(bound[0].port()));
    ensure!(
        !ep.bound_sockets()
            .iter()
            .any(|a| a.is_ipv4() && a.port() == bound[0].port())
    );
    trace("fresh_bound");
    let Some(local) = observe(&socket, net, trace).await else {
        tx.write_all(&[0]).await?;
        tx.finish()?;
        anyhow::bail!("no consistent mapping");
    };
    let mut challenge = [0; 16];
    let before = counters(&socket);
    getrandom::fill(&mut challenge).map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
    trace(if local.port() != bound[0].port() {
        "fresh_translated"
    } else {
        "fresh_preserved"
    });
    tx.write_all(&[1]).await?;
    tx.write_all(&local.ip().octets()).await?;
    tx.write_all(&local.port().to_be_bytes()).await?;
    tx.write_all(&challenge).await?;
    let mut ready = [0];
    rx.read_exact(&mut ready).await?;
    if ready != [1] {
        trace("fresh_peer_declined");
        anyhow::bail!("no peer mapping");
    }
    let mut ip = [0; 4];
    let mut port = [0; 2];
    let mut peer = [0; 16];
    rx.read_exact(&mut ip).await?;
    rx.read_exact(&mut port).await?;
    rx.read_exact(&mut peer).await?;
    let addr = SocketAddrV4::new(ip.into(), u16::from_be_bytes(port));
    ensure!(valid(addr, net) && addr != local && peer != challenge);
    ensure!(transport::selected(base) == "relay" && socket.bound_sockets() == bound);
    // Arm before dialing. Only the exact destination on this binding can
    // release the other side. The parent keeps carrying normal traffic.
    let started = match mode.starts_first(server) {
        Some(true) => {
            #[cfg(feature = "direct-diagnostics")]
            ensure!(counters(&socket).0 == before.0, "UDP sent before trial");
            let sent = socket.watch_ipv4_send(addr).context("no IPv4 binding")?;
            let target =
                EndpointAddr::from_parts(base.remote_id(), [TransportAddr::Ip(addr.into())]);
            let connecting = socket
                .connect_with_opts(target, base.alpn(), Default::default())
                .await?;
            trace("fresh_dial");
            timeout(window, sent).await??;
            ensure!(transport::selected(base) == "relay");
            trace("fresh_first_tx");
            tx.write_all(&[3]).await?;
            trace("fresh_start_sent");
            Some(connecting)
        }
        Some(false) => {
            trace("fresh_wait_start");
            rx.read_exact(&mut ready).await?;
            ensure!(ready == [3] && transport::selected(base) == "relay");
            trace("fresh_start_received");
            {
                let (sent, received) = counters(&socket);
                if received > before.1 {
                    trace("fresh_rx_before_dial");
                }
                if sent > before.0 {
                    trace("fresh_tx_before_dial");
                }
            }
            None
        }
        None => None,
    };
    trace("fresh_punch");
    let round = Round {
        socket: &socket,
        parent: base,
        remote: addr,
        challenge,
        peer,
        mode,
        before,
    };
    let result = {
        let log = std::sync::Mutex::new(&mut *trace);
        timeout(
            window,
            Box::pin(round.connect(started, |label| {
                if let Ok(mut f) = log.lock() {
                    f(label);
                }
            })),
        )
        .await
    };
    let link = match result {
        Ok(Ok(link)) => Some(link),
        Ok(Err(_)) => {
            trace("fresh_order_failed");
            None
        }
        Err(_) => {
            trace("fresh_order_deadline");
            None
        }
    };
    #[cfg(all(test, feature = "direct-tests"))]
    let link = if control.lose_results > 0 {
        control.lose_results -= 1;
        None
    } else {
        link
    };
    // Barrier on the parent. A one-sided timeout retires *both* candidates
    // before negotiating another pair. Never release a split winner.
    let direction = link
        .as_ref()
        .map_or(0, |link| if link.side() != base.side() { 1 } else { 2 });
    tx.write_all(&[2, direction]).await?;
    let mut ack = [0; 2];
    rx.read_exact(&mut ack).await?;
    ensure!(ack[0] == 2 && ack[1] <= 2);
    if direction == 0 || ack[1] == 0 {
        if ack[1] == 0 {
            trace("fresh_peer_retired");
        }
        if let Some(link) = link {
            link.close(0u32.into(), b"round retired");
        }
        return Ok(None);
    }
    ensure!(ack[1] == direction);
    let link = link.context("missing winner")?;
    ensure!(
        socket.bound_sockets() == bound
            && transport::selected(&link) == "direct"
            && link.close_reason().is_none()
            && base.close_reason().is_none()
            && transport::selected(base) == "relay"
    );
    let order = mode
        .starts_first(server)
        .map(|local| Preference::new(base, local));
    Ok(Some(Path {
        link,
        socket,
        order,
    }))
}

pub(super) async fn run(
    ep: &Endpoint,
    base: &Connection,
    net: Network,
    mode: Mode,
    mut trace: impl FnMut(&'static str),
) -> Option<Path> {
    if !net.uses_relay() || base.close_reason().is_some() || transport::selected(base) != "relay" {
        return None;
    }
    // The original client may still be waiting for the reverse QNT round.
    let budget = if base.side() == Side::Client {
        WAIT * 3
    } else {
        WAIT
    };
    #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
    let budget = if mode == Mode::ObserveBoth {
        WAIT * 2
    } else {
        budget
    };
    let budget = if matches!(mode, Mode::Adaptive(_)) {
        budget + WAIT * 2
    } else {
        budget
    };
    // Keep endpoint creation and the QUIC handshakes off the parent's stack.
    match timeout(budget, Box::pin(negotiate(ep, base, net, mode, &mut trace))).await {
        Ok(Ok(path)) => Some(path),
        Ok(Err(_)) => {
            trace("fresh_failed");
            None
        }
        Err(_) => {
            trace("fresh_deadline");
            None
        }
    }
}
