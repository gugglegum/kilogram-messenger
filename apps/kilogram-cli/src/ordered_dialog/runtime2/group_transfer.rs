//! Bounded turn of group delivery on an already authenticated primary contact link.
use super::{admission::Link2, owner::Owner2, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::groups_v1::{self as group, Packet, Payload};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

pub(super) const LANE: u8 = 2;

pub(super) fn supports_files(connection: &Connection) -> bool {
    supports_groups(connection) || connection.alpn() == kilogram_protocol::attachments_v1::ALPN
}

pub(super) fn supports_groups(connection: &Connection) -> bool {
    connection.alpn() == group::ALPN || supports_group_files(connection)
}

pub(super) fn supports_group_files(connection: &Connection) -> bool {
    connection.alpn() == kilogram_protocol::group_files_v1::ALPN || supports_channels(connection)
}

pub(super) fn supports_channels(connection: &Connection) -> bool {
    connection.alpn() == kilogram_protocol::channels_v1::ALPN || supports_revisions(connection)
}

pub(super) fn supports_revisions(connection: &Connection) -> bool {
    connection.alpn() == kilogram_protocol::revisions_v1::ALPN
        || scoped_protocol(connection)
        || supports_replies(connection)
}

pub(super) fn supports_replies(connection: &Connection) -> bool {
    use kilogram_protocol::replies_v1;
    let protocol = connection.alpn();
    protocol == replies_v1::ALPN || protocol == replies_v1::SCOPED_ALPN || supports_reactions(connection)
}

pub(super) fn supports_reactions(connection: &Connection) -> bool {
    use kilogram_protocol::reactions_v1;
    [reactions_v1::ALPN, reactions_v1::SCOPED_ALPN].contains(&connection.alpn())
}

pub(super) fn scoped_protocol(connection: &Connection) -> bool {
    connection.alpn() == wire::SCOPED_DIRECT_ALPN || connection.alpn() == kilogram_protocol::replies_v1::SCOPED_ALPN
        || connection.alpn() == kilogram_protocol::reactions_v1::SCOPED_ALPN
}

fn live(link: &Link2) -> Result<()> {
    ensure!(
        link.valid.load(Ordering::Acquire) && Instant::now() < link.deadline,
        "Group lease ended"
    );
    Ok(())
}

async fn write(send: &mut SendStream, link: &Link2, packet: Option<&Packet>) -> Result<()> {
    live(link)?;
    let payload = packet
        .map(|packet| group::encode(packet, group::MAX_CONTROL))
        .transpose()?;
    let length = payload.as_ref().map_or(0, Vec::len);
    send.write_all(&u32::try_from(length)?.to_be_bytes())
        .await?;
    if let Some(payload) = payload {
        send.write_all(&payload).await?;
    }
    Ok(())
}

async fn read(receive: &mut RecvStream) -> Result<Option<Packet>> {
    let mut length = [0; 4];
    receive.read_exact(&mut length).await?;
    let length = usize::try_from(u32::from_be_bytes(length))?;
    if length == 0 {
        return Ok(None);
    }
    ensure!(length <= group::MAX_CONTROL, "Group frame length");
    let mut bytes = vec![0; length];
    receive.read_exact(&mut bytes).await?;
    Ok(Some(group::decode(&bytes, group::MAX_CONTROL)?))
}

async fn reply(receive: &mut RecvStream) -> Result<Option<Packet>> {
    let packet = read(receive).await?;
    ensure!(
        packet.as_ref().is_none_or(|packet| matches!(
            packet.data.payload,
            Payload::Receipt { .. } | Payload::RelayAdvance(_) | Payload::DecisionEvidence(_)
                | Payload::ScopedControl { .. } | Payload::ReactionReceipt(_)
        )),
        "Group reply type"
    );
    Ok(packet)
}

async fn eof(receive: &mut RecvStream) -> Result<()> {
    let mut trailing = [0];
    ensure!(
        receive.read(&mut trailing).await?.is_none(),
        "Trailing group bytes"
    );
    Ok(())
}

async fn receive_packet(
    handle: &Handle2,
    link: &Link2,
    packet: Option<Packet>,
) -> Result<Option<Packet>> {
    if let Some(packet) = packet {
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        let is_reaction = packet.data.payload.requires_reactions();
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        let started = Instant::now();
        let owned = link.clone();
        let result = if matches!(&packet.data.payload,
            Payload::ScopedControl { control } if Owner2::legacy_preparation_payload(control))
        {
            let permit = super::recovery_readout::StreamTurn::for_link(link);
            let turn = permit.0.clone();
            handle.call(move |owner| owner.group_ingest_with_turn(&owned, packet, Some(&turn))).await
        } else {
            handle.call(move |owner| owner.group_ingest(&owned, packet)).await
        };
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if is_reaction {
            eprintln!("reaction_room_ingress context={} elapsed_ms={} response={}",
                link.c, started.elapsed().as_millis(),
                match &result {
                    Ok(Some(packet)) if matches!(packet.data.payload, Payload::ReactionReceipt(_)) => "typed-receipt",
                    Ok(Some(_)) => "other",
                    Ok(None) => "none",
                    Err(_) => "refused",
                });
        }
        if let Err(error) = &result {
            handle.resources.group_failed();
            if handle.diagnostics.enabled() {
                eprintln!("group_ingress_refused {error}");
            }
        }
        return result;
    }
    Ok(None)
}

async fn pending(handle: &Handle2, link: &Link2) -> Result<Option<Packet>> {
    let owned = link.clone();
    handle.call(move |owner| owner.group_outgoing(&owned)).await.inspect_err(|error| {
        if handle.diagnostics.enabled() {
            eprintln!("group_egress_refused {error}");
        }
    })
}

pub(super) async fn serve(
    handle: &Handle2,
    link: &Link2,
    mut send: SendStream,
    mut recv: RecvStream,
) -> Result<()> {
    let _permit = handle.group_turn.clone().try_acquire_owned()?;
    let _count = handle.resources.group_started();
    send.set_priority(-1)?;
    let incoming = read(&mut recv).await?;
    let receipt = receive_packet(handle, link, incoming)
        .await
        .unwrap_or_default();
    write(&mut send, link, receipt.as_ref()).await?;
    // Let the sender commit the receipt before a second Owner turn competes for
    // time on this stream. Both packets still carry their own signed identities.
    let send_pending = pending(handle, link).await.unwrap_or_default();
    write(&mut send, link, send_pending.as_ref()).await?;
    send.finish()?;
    let acknowledgement = reply(&mut recv).await?;
    eof(&mut recv).await?;
    let _ = receive_packet(handle, link, acknowledgement).await;
    Ok(())
}

async fn exchange(handle: &Handle2, connection: &Connection, link: &Link2) -> Result<()> {
    let _permit = handle.group_turn.clone().try_acquire_owned()?;
    let _count = handle.resources.group_started();
    // The owner lookup can outlast this turn. Do it before opening a stream
    // so an interrupted lookup does not leave a lane without its first byte.
    let queued = pending(handle, link).await?;
    live(link)?;
    let (mut send, mut receive) = connection.open_bi().await?;
    send.set_priority(-1)?;
    live(link)?;
    send.write_all(&[LANE]).await?;
    write(&mut send, link, queued.as_ref()).await?;
    let receipt = reply(&mut receive).await?;
    let response = receive_packet(handle, link, receipt).await.unwrap_or_default()
        .filter(|packet| matches!(packet.data.payload,
            Payload::DecisionEvidence(_) | Payload::ScopedControl { .. }));
    let incoming = read(&mut receive).await?;
    eof(&mut receive).await?;
    let acknowledgement = receive_packet(handle, link, incoming)
        .await
        .unwrap_or_default();
    write(&mut send, link, response.as_ref().or(acknowledgement.as_ref())).await?;
    send.finish()?;
    Ok(())
}

pub(super) async fn run(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
    direct_turns: &tokio::sync::Notify,
) -> Result<()> {
    if !supports_groups(connection) || link.c % 2 != 0 {
        return Ok(());
    }
    let mut scoped_turn = 0usize;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(350)) => (),
            _ = direct_turns.notified() => (),
        }
        live(link)?;
        if scoped_protocol(connection) {
            // Stagger turns across active scoped connections. A notification
            // from Direct can otherwise wake multiple competing turns at once.
            let delay = 25 + u64::from(link.binding[scoped_turn % link.binding.len()] % 128);
            scoped_turn = scoped_turn.wrapping_add(1);
            tokio::time::sleep(Duration::from_millis(delay)).await;
            live(link)?;
        }
        let deadline = link.deadline.min(Instant::now() + Duration::from_secs(3));
        let _result = tokio::time::timeout_at(
            tokio::time::Instant::from_std(deadline),
            exchange(handle, connection, link),
        )
        .await;
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if let Ok(Err(error)) = _result {
            eprintln!("reaction_room_stream context={} {error:#}", link.c);
        }
    }
}
