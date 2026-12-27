//! One explicitly bound IPv4 transport. No lookup, discovery or relay.
use super::*;
use iroh::{
    EndpointAddr,
    endpoint::{Incoming, presets},
};
use std::net::{Ipv4Addr, SocketAddr};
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
    pub endpoint: Id,
    pub packet: Packet,
    pub response: oneshot::Sender<Response>,
}

pub(super) struct Outcome {
    pub scope: Option<Id>,
    pub serial: u64,
    pub result: Result<(Connection, Response)>,
}

pub(super) async fn bind(key: iroh::SecretKey, ip: Ipv4Addr, port: u16) -> Result<(Endpoint, u16)> {
    let ep = Endpoint::builder(presets::Minimal)
        .clear_ip_transports()
        .clear_relay_transports()
        .secret_key(key)
        .alpns(vec![ALPN.to_vec()])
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

fn check_path(conn: &Connection, ip: Ipv4Addr) -> Result<()> {
    ensure!(
        conn.paths().iter().any(|p| p.is_selected()
            && matches!(p.remote_addr(),iroh::TransportAddr::Ip(a) if a.ip()==ip)),
        "unexpected transport path"
    );
    Ok(())
}

pub(super) async fn accept(
    incoming: Incoming,
    allowed: Ipv4Addr,
    tx: mpsc::Sender<RequestIn>,
) -> Result<()> {
    if !matches!(incoming.remote_addr(),iroh::endpoint::IncomingAddr::Ip(a) if a.ip()==allowed) {
        incoming.refuse();
        anyhow::bail!("unexpected source address");
    }
    let conn = timeout(WAIT, async { incoming.await }).await??;
    ensure!(conn.alpn() == ALPN);
    let endpoint = *conn.remote_id().as_bytes();
    loop {
        let (mut send, mut receive) = conn.accept_bi().await?;
        check_path(&conn, allowed)?;
        timeout(WAIT, async {
            let packet = decode::<Packet>(&receive.read_to_end(MAX_FRAME).await?)?;
            let (response, rx) = oneshot::channel();
            tx.send(RequestIn {
                endpoint,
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
        .await??;
    }
}

pub(super) async fn exchange(
    ep: Endpoint,
    route: Route,
    link: Option<Connection>,
    packet: Packet,
) -> Result<(Connection, Response)> {
    timeout(WAIT, async {
        let id = iroh::EndpointId::from_bytes(&route.endpoint)?;
        let conn = match link {
            Some(link) => link,
            None => {
                let addr =
                    EndpointAddr::new(id).with_ip_addr(SocketAddr::from((route.ip, route.port)));
                ep.connect(addr, ALPN).await?
            }
        };
        ensure!(
            conn.alpn() == ALPN && conn.remote_id() == id,
            "wrong connection"
        );
        check_path(&conn, route.ip)?;
        let bytes = postcard::to_allocvec(&packet)?;
        ensure!(bytes.len() <= MAX_FRAME, "oversize packet");
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(&bytes).await?;
        send.finish()?;
        let response = decode(&recv.read_to_end(MAX_FRAME).await?)?;
        check_path(&conn, route.ip)?;
        Ok((conn, response))
    })
    .await?
}
