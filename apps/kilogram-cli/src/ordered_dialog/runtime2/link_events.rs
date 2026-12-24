//! One bounded, reliable reverse stream, only on the negotiated event ALPN.
//! A byte is a scheduling hint. It carries no identity, slot, message or ACK.
//! The regular authenticated round remains the only source of delivery facts.
use super::*;
use iroh::endpoint::{RecvStream, SendStream};
use tokio::sync::watch;

const OPEN: u8 = 3;
const WAKE: u8 = 1;
const CREDIT: u8 = 2;

pub(super) struct Stream(SendStream, RecvStream);
pub(super) struct Listener(Stream, watch::Receiver<()>);

fn live(link: &Link2) -> Result<()> {
    ensure!(
        link.valid.load(Ordering::Acquire) && Instant::now() < link.deadline,
        "Expired event link"
    );
    Ok(())
}

async fn read(rx: &mut RecvStream, byte: u8) -> Result<()> {
    let mut buf = [0];
    ensure!(
        rx.read(&mut buf).await? == Some(1) && buf[0] == byte,
        "Unexpected event byte or EOF"
    );
    Ok(())
}

fn limit(link: &Link2) -> tokio::time::Instant {
    link.deadline
        .min(Instant::now() + Duration::from_secs(15))
        .into()
}

pub(super) async fn listen(
    connection: &Connection,
    link: &Link2,
    ready: watch::Receiver<()>,
) -> Result<Option<Listener>> {
    if !transport::event_link(connection) {
        return Ok(None);
    }
    tokio::time::timeout_at(limit(link), async {
        let (mut tx, mut rx) = connection.open_bi().await?;
        live(link)?;
        tx.write_all(&[OPEN]).await?;
        read(&mut rx, OPEN).await?;
        Ok(Some(Listener(Stream(tx, rx), ready)))
    })
    .await?
}

pub(super) async fn connect(connection: &Connection, link: &Link2) -> Result<Option<Stream>> {
    if !transport::event_link(connection) {
        return Ok(None);
    }
    tokio::time::timeout_at(limit(link), async {
        let (mut tx, mut rx) = connection.accept_bi().await?;
        read(&mut rx, OPEN).await?;
        live(link)?;
        tx.write_all(&[OPEN]).await?;
        Ok(Some(Stream(tx, rx)))
    })
    .await?
}

pub(super) async fn notify(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
    listener: Option<Listener>,
) -> Result<()> {
    let Some(Listener(Stream(mut tx, mut rx), mut ready)) = listener else {
        return std::future::pending().await;
    };
    tokio::time::timeout_at(link.deadline.into(), async {
        loop {
            tokio::select! {
                _ = connection.closed() => anyhow::bail!("Event connection closed"),
                changed = ready.changed() => changed.context("Owner stopped")?,
            }
            let owned = link.clone();
            handle
                .call(move |owner| {
                    owner.require(owned.c, true)?;
                    let lease = owner.leases[context_index(owned.c)]
                        .as_ref()
                        .context("Missing event lease")?;
                    ensure!(lease.generation == owned.generation && lease.binding == owned.binding);
                    Ok(())
                })
                .await?;
            // At most one outstanding notification. Commits during backpressure
            // are coalesced by watch and delivered after the next credit.
            live(link)?;
            tx.write_all(&[WAKE]).await?;
            read(&mut rx, CREDIT).await?;
        }
    })
    .await?
}

pub(super) async fn next_turn(
    stream: &mut Stream,
    local: &mut watch::Receiver<()>,
    link: &Link2,
    active: bool,
) -> Result<()> {
    let Stream(tx, rx) = stream;
    tokio::time::timeout_at(link.deadline.into(), async {
        tokio::select! {
            changed = local.changed() => changed.context("Owner stopped")?,
            result = read(rx, WAKE) => {
                result?;
                live(link)?;
                tx.write_all(&[CREDIT]).await?;
            }
            // Only drain an unfinished turn. No periodic Head/AckBatch when idle.
            _ = tokio::time::sleep(Duration::from_millis(25)), if active => {}
        }
        live(link)
    })
    .await?
}
