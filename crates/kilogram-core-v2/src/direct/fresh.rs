//! Last direct opportunity on a new socket, scoped to one authenticated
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

const OFFER: &[u8] = b"KG/udp/2";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Race,
    // Controlled comparisons only. Both endpoints still send Initials,
    // but just one accepts, reproducing the original role restriction.
    #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
    ServerOnly,
    #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
    ClientOnly,
    #[cfg(feature = "direct-diagnostics")]
    ServerFirst,
    #[cfg(feature = "direct-diagnostics")]
    ClientFirst,
    #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
    ObserveBoth,
}

impl Mode {
    fn listens(self, _server: bool) -> bool {
        match self {
            Self::Race => true,
            #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
            Self::ServerOnly => !_server,
            #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
            Self::ClientOnly => _server,
            #[cfg(any(feature = "direct-diagnostics", all(test, feature = "direct-tests")))]
            Self::ObserveBoth => true,
            #[cfg(feature = "direct-diagnostics")]
            Self::ServerFirst | Self::ClientFirst => true,
        }
    }

    #[cfg(feature = "direct-diagnostics")]
    fn starts_first(self, server: bool) -> Option<bool> {
        match self {
            Self::ServerFirst => Some(server),
            // Hold the opening order constant when isolating which QUIC
            // connection can be used after the exchange has started.
            Self::ClientFirst | Self::ServerOnly | Self::ClientOnly => Some(!server),
            Self::Race | Self::ObserveBoth => None,
        }
    }
}

// Only the owner holds the receiver. Dropping it cancels even a pending
// DNS lookup or stream read. Retain the spent slot until its parent changes.
pub(super) struct Trial {
    parent: WeakConnectionHandle,
    direct: Arc<OnceLock<WeakConnectionHandle>>,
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
            .upgrade()
            .filter(|c| c.close_reason().is_none() && transport::selected(c) == "direct")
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
        scope: Id,
        incoming: &mpsc::Sender<RequestIn>,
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
        tasks.spawn(async move {
            let work = async {
                reciprocal::probe(&ep, weak.clone(), net, crossed, phase).await;
                let Some(parent) = weak.upgrade() else { return };
                let Some(path) = attempt(&ep, &parent, net, phase).await else {
                    return;
                };
                if direct.set(path.link.weak_handle()).is_err() || tx.try_send(()).is_err() {
                    return;
                }
                tokio::select! {
                    _=parent.closed()=>{},
                    _=path.socket.closed()=>{},
                    _=path.link.closed()=>{},
                    _=transport::serve_fresh(&path.link,&parent,scope,net,&incoming)=>{},
                }
            };
            tokio::select! {
                biased;
                _=tx.closed()=>{},
                _=work=>{},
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
    let (a, b) = tokio::join!(
        mapping::binding(ep, "stun.cloudflare.com"),
        mapping::binding(ep, "global.stun.twilio.com")
    );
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

struct Round<'a> {
    socket: &'a Endpoint,
    parent: &'a Connection,
    remote: SocketAddrV4,
    challenge: [u8; 16],
    peer: [u8; 16],
    mode: Mode,
    #[cfg(feature = "direct-diagnostics")]
    before: (u64, u64),
}

// Sample after STUN and before announcing this port. Keep even a timed-out
// trial observable, without recording addresses or datagram contents.
#[cfg(feature = "direct-diagnostics")]
fn counters(ep: &Endpoint) -> (u64, u64) {
    let m = &ep.metrics().socket;
    (m.send_ipv4.get(), m.recv_data_ipv4.get())
}

#[cfg(feature = "direct-diagnostics")]
struct Observe<'a, F: Fn(&'static str)>(&'a Round<'a>, &'a F);

#[cfg(feature = "direct-diagnostics")]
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
        #[cfg(feature = "direct-diagnostics")] started: Option<iroh::endpoint::Connecting>,
        trace: impl Fn(&'static str),
    ) -> Result<Connection> {
        #[cfg(feature = "direct-diagnostics")]
        let _observe = Observe(self, &trace);
        let dial = async {
            #[cfg(feature = "direct-diagnostics")]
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
}

impl Drop for Path {
    fn drop(&mut self) {
        self.link.close(0u32.into(), b"trial ended");
    }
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
    let mut tx = base.open_uni().await?;
    if server {
        trace("fresh_offer");
        tx.write_all(OFFER).await?;
    }
    let mut rx = base.accept_uni().await?;
    let mut magic = [0; OFFER.len()];
    rx.read_exact(&mut magic).await?;
    ensure!(magic == OFFER);
    if !server {
        tx.write_all(OFFER).await?;
    }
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
    #[cfg(feature = "direct-diagnostics")]
    let before = counters(&socket);
    getrandom::fill(&mut challenge).map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
    #[cfg(feature = "direct-diagnostics")]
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
    // Controlled experiment only. This endpoint has finished both STUN
    // transactions and has just one QUIC destination. IpSender updates
    // send_ipv4 only on a successful UDP send. Queueing a dial is not
    // enough to release the other peer, which may run on a faster CPU.
    #[cfg(feature = "direct-diagnostics")]
    let started = match mode.starts_first(server) {
        Some(true) => {
            ensure!(counters(&socket).0 == before.0, "UDP sent before trial");
            let target =
                EndpointAddr::from_parts(base.remote_id(), [TransportAddr::Ip(addr.into())]);
            let connecting = socket
                .connect_with_opts(target, base.alpn(), Default::default())
                .await?;
            trace("fresh_dial");
            tokio::task::yield_now().await;
            // Only a diagnostic waits for this counter. The enclosing
            // deadline bounds a stalled OS send. Never spin in the runtime.
            let mut gap = Duration::from_millis(1);
            while counters(&socket).0 == before.0 {
                tokio::time::sleep(gap).await;
                gap *= 2;
            }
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
            let (sent, received) = counters(&socket);
            if received > before.1 {
                trace("fresh_rx_before_dial");
            }
            if sent > before.0 {
                trace("fresh_tx_before_dial");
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
        #[cfg(feature = "direct-diagnostics")]
        before,
    };
    let link = {
        let log = std::sync::Mutex::new(&mut *trace);
        round
            .connect(
                #[cfg(feature = "direct-diagnostics")]
                started,
                |label| {
                    if let Ok(mut f) = log.lock() {
                        f(label);
                    }
                },
            )
            .await?
    };
    // Confirm the same winning direction on the authenticated parent.
    let direction = if link.side() != base.side() { 1 } else { 2 };
    tx.write_all(&[2, direction]).await?;
    tx.finish()?;
    ensure!(rx.read_to_end(2).await? == [2, direction]);
    ensure!(
        socket.bound_sockets() == bound
            && transport::selected(&link) == "direct"
            && link.close_reason().is_none()
            && base.close_reason().is_none()
            && transport::selected(base) == "relay"
    );
    trace("fresh_confirmed");
    Ok(Path { link, socket })
}

pub(super) async fn attempt(
    ep: &Endpoint,
    base: &Connection,
    net: Network,
    trace: impl FnMut(&'static str),
) -> Option<Path> {
    run(ep, base, net, Mode::Race, trace).await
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
    // This one-shot fallback includes endpoint creation and two QUIC
    // handshakes. Keep its large state out of the parent task's stack.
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
