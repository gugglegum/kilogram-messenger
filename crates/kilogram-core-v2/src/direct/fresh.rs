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

const OFFER: &[u8] = b"KG/udp/1";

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

async fn connect(ep: &Endpoint, base: &Connection, remote: SocketAddrV4) -> Result<Connection> {
    let addr = EndpointAddr::from_parts(base.remote_id(), [TransportAddr::Ip(remote.into())]);
    let dial = ep.connect(addr, base.alpn());
    // The original server initiates. The other end sends QUIC Initials
    // concurrently to open its NAT filter, but keeps only the incoming link.
    let link = if base.side() == Side::Server {
        dial.await?
    } else {
        let accept = async {
            loop {
                let incoming = ep.accept().await.context("socket closed")?;
                if matches!(incoming.remote_addr(), IncomingAddr::Ip(SocketAddr::V4(a)) if a == remote)
                {
                    break Ok::<_, anyhow::Error>(incoming.await?);
                }
                incoming.ignore();
            }
        };
        tokio::pin!(accept);
        tokio::select! {
            c=&mut accept=>c?,
            _=dial=>accept.await?,
        }
    };
    ensure!(link.remote_id() == base.remote_id() && link.alpn() == base.alpn());
    ensure!(
        link.paths()
            .iter()
            .any(|p| p.is_selected() && p.remote_addr() == &TransportAddr::Ip(remote.into()))
    );
    Ok(link)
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
    getrandom::fill(&mut challenge).map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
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
    trace("fresh_punch");
    let link = connect(&socket, base, addr).await?;
    trace("fresh_handshake");
    // Prove both directions on the new connection and bind it to this
    // particular parent before either side permits any chat bytes.
    let mut proof = link.open_uni().await?;
    proof.write_all(&peer).await?;
    proof.finish()?;
    ensure!(link.accept_uni().await?.read_to_end(16).await? == challenge);
    tx.write_all(&[2]).await?;
    tx.finish()?;
    ensure!(rx.read_to_end(1).await? == [2]);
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
    match timeout(budget, negotiate(ep, base, net, &mut trace)).await {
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
