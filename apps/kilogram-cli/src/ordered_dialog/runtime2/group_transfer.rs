//! Bounded turn of group delivery on an already authenticated primary contact link.
use super::{admission::Link2, owner::Owner2, runtime::Handle2, *};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kilogram_protocol::groups_v1::{self as group, Packet, Payload};
use kilogram_transport_iroh::ordered2::base_alpn;
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

pub(super) const LANE: u8 = 2;

pub(super) fn supports_files(connection: &Connection) -> bool {
    supports_groups(connection)
        || base_alpn(connection.alpn()) == kilogram_protocol::attachments_v1::ALPN
}

pub(super) fn supports_groups(connection: &Connection) -> bool {
    base_alpn(connection.alpn()) == group::ALPN || supports_group_files(connection)
}

pub(super) fn supports_group_files(connection: &Connection) -> bool {
    base_alpn(connection.alpn()) == kilogram_protocol::group_files_v1::ALPN
        || supports_channels(connection)
}

pub(super) fn supports_channels(connection: &Connection) -> bool {
    base_alpn(connection.alpn()) == kilogram_protocol::channels_v1::ALPN
        || supports_revisions(connection)
}

pub(super) fn supports_revisions(connection: &Connection) -> bool {
    base_alpn(connection.alpn()) == kilogram_protocol::revisions_v1::ALPN
        || scoped_protocol(connection)
        || supports_replies(connection)
}

pub(super) fn supports_replies(connection: &Connection) -> bool {
    use kilogram_protocol::replies_v1;
    let protocol = base_alpn(connection.alpn());
    protocol == replies_v1::ALPN
        || protocol == replies_v1::SCOPED_ALPN
        || supports_reactions(connection)
}

pub(super) fn supports_reactions(connection: &Connection) -> bool {
    use kilogram_protocol::reactions_v1;
    [reactions_v1::ALPN, reactions_v1::SCOPED_ALPN].contains(&base_alpn(connection.alpn()))
}

pub(super) fn scoped_protocol(connection: &Connection) -> bool {
    base_alpn(connection.alpn()) == wire::SCOPED_DIRECT_ALPN
        || base_alpn(connection.alpn()) == kilogram_protocol::replies_v1::SCOPED_ALPN
        || base_alpn(connection.alpn()) == kilogram_protocol::reactions_v1::SCOPED_ALPN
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
            Payload::Receipt { .. }
                | Payload::RelayAdvance(_)
                | Payload::DecisionEvidence(_)
                | Payload::ScopedControl { .. }
                | Payload::ReactionReceipt(_)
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
            handle
                .call(move |owner| owner.group_ingest_with_turn(&owned, packet, Some(&turn)))
                .await
        } else {
            handle
                .call(move |owner| owner.group_ingest(&owned, packet))
                .await
        };
        #[cfg(all(test, feature = "verification-scoped-fixture"))]
        if is_reaction {
            eprintln!(
                "reaction_room_ingress context={} elapsed_ms={} response={}",
                link.c,
                started.elapsed().as_millis(),
                match &result {
                    Ok(Some(packet))
                        if matches!(packet.data.payload, Payload::ReactionReceipt(_)) =>
                        "typed-receipt",
                    Ok(Some(_)) => "other",
                    Ok(None) => "none",
                    Err(_) => "refused",
                }
            );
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

// One input, one reply and one (possibly empty) final response. A peer can
// enter the Owner phase only once per frame, never extend the turn by trickling
// bytes, and never turn a processing marker into delivery evidence.
const IO_WAIT: Duration = Duration::from_secs(3);
const OWNER_WAIT: Duration = Duration::from_secs(10);
const TURN_LIMIT: Duration = Duration::from_secs(15);
const PROCESSING: u8 = 1;
const FINISHED: u8 = 2;

struct Turn<'a> {
    handle: &'a Handle2,
    link: &'a Link2,
    end: Instant,
}

impl<'a> Turn<'a> {
    fn new(handle: &'a Handle2, link: &'a Link2) -> Self {
        Self {
            handle,
            link,
            end: link.deadline.min(Instant::now() + TURN_LIMIT),
        }
    }

    async fn phase<T>(
        &self,
        budget: Duration,
        stage: &'static str,
        work: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        live(self.link)?;
        let limit = self.end.min(Instant::now() + budget);
        if Instant::now() < limit {
            if let Ok(result) = tokio::time::timeout_at(limit.into(), work).await {
                return result;
            }
        }
        #[cfg(test)]
        self.handle
            .resources
            .room_timeouts
            .fetch_add(1, Ordering::Relaxed);
        anyhow::bail!("Room deadline: {stage}")
    }

    async fn apply(&self, send: &mut SendStream, packet: Option<Packet>) -> Result<Option<Packet>> {
        self.phase(IO_WAIT, "processing marker", async {
            send.write_all(&[PROCESSING]).await?;
            Ok(())
        })
        .await?;
        let result = self
            .phase(
                OWNER_WAIT,
                "local owner",
                receive_packet(self.handle, self.link, packet),
            )
            .await?;
        self.phase(IO_WAIT, "completion marker", async {
            send.write_all(&[FINISHED]).await?;
            Ok(())
        })
        .await?;
        Ok(result)
    }

    async fn remote(&self, recv: &mut RecvStream) -> Result<()> {
        self.phase(IO_WAIT, "peer input", marker(recv, PROCESSING))
            .await?;
        self.phase(OWNER_WAIT, "peer owner", marker(recv, FINISHED))
            .await
    }
}

async fn marker(recv: &mut RecvStream, expected: u8) -> Result<()> {
    let mut tag = [0];
    recv.read_exact(&mut tag).await?;
    ensure!(tag == [expected], "Unexpected room phase");
    Ok(())
}

pub(super) async fn serve(
    handle: &Handle2,
    link: &Link2,
    mut send: SendStream,
    mut recv: RecvStream,
) -> Result<()> {
    let _permit = handle.group_turn.clone().try_acquire_owned()?;
    let _count = handle.resources.group_started();
    let turn = Turn::new(handle, link);
    send.set_priority(-1)?;
    let incoming = turn.phase(IO_WAIT, "incoming", read(&mut recv)).await?;
    ensure!(incoming.is_some(), "Empty event turn");
    let receipt = turn.apply(&mut send, incoming).await?;
    turn.phase(
        IO_WAIT,
        "send reply",
        write(&mut send, link, receipt.as_ref()),
    )
    .await?;
    turn.remote(&mut recv).await?;
    let response = turn
        .phase(IO_WAIT, "final response", async {
            let response = reply(&mut recv).await?;
            eof(&mut recv).await?;
            Ok(response)
        })
        .await?;
    turn.apply(&mut send, response).await?;
    // Only the final FIN releases the initiating link's scheduling hint.
    send.finish()?;
    Ok(())
}

async fn transfer(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
    packet: Packet,
) -> Result<()> {
    let turn = Turn::new(handle, link);
    let (mut send, mut receive) = turn
        .phase(IO_WAIT, "open and send", async {
            let (mut send, receive) = connection.open_bi().await?;
            send.set_priority(-1)?;
            live(link)?;
            send.write_all(&[LANE]).await?;
            write(&mut send, link, Some(&packet)).await?;
            Ok((send, receive))
        })
        .await?;
    turn.remote(&mut receive).await?;
    let receipt = turn
        .phase(IO_WAIT, "read reply", reply(&mut receive))
        .await?;
    let response = turn.apply(&mut send, receipt).await?.filter(|packet| {
        matches!(
            packet.data.payload,
            Payload::DecisionEvidence(_) | Payload::ScopedControl { .. }
        )
    });
    turn.phase(
        IO_WAIT,
        "send response",
        write(&mut send, link, response.as_ref()),
    )
    .await?;
    send.finish()?;
    turn.remote(&mut receive).await?;
    turn.phase(IO_WAIT, "peer FIN", eof(&mut receive)).await
}

// A bounded, connection-local suppression set for advisory state. Never
// suppress data, membership debt, decisions, recovery pieces or receipts.
#[derive(Clone, Default)]
pub(super) struct SentHints(std::collections::VecDeque<Id>);

impl SentHints {
    fn key(packet: &Packet) -> Result<Option<Id>> {
        let hint = match &packet.data.payload {
            Payload::HeadHint { .. }
            | Payload::ScopedDisclosure { .. }
            | Payload::ChannelCursor(_)
            | Payload::ChannelWindowExhausted(_) => true,
            Payload::ScopedControl { control } => !Owner2::legacy_preparation_payload(control),
            _ => false,
        };
        Ok(if hint {
            Some(group::frame_id(packet)?)
        } else {
            None
        })
    }

    pub(super) fn seen(&self, packet: &Packet) -> Result<bool> {
        Ok(Self::key(packet)?.is_some_and(|id| self.0.contains(&id)))
    }

    fn remember(&mut self, id: Id) {
        if self.0.len() >= 128 {
            self.0.pop_front();
        }
        self.0.push_back(id);
    }
}

pub(super) async fn run(
    handle: &Handle2,
    connection: &Connection,
    link: &Link2,
    passive: bool,
) -> Result<()> {
    if !supports_groups(connection) || link.c % 2 != 0 {
        return Ok(());
    }
    let mut changes = handle.stored.subscribe();
    let mut hints = SentHints::default();
    let mut failures = 0u32;
    loop {
        live(link)?;
        changes.borrow_and_update();
        let turn = async {
            // Wait out an existing exchange, but never block ingress with an
            // empty selector. The serial Owner does not hold a stream permit.
            drop(handle.group_turn.acquire().await?);
            live(link)?;
            let owned = link.clone();
            let sent = hints.clone();
            let (queued, due) = handle
                .call(move |owner| {
                    // Passive links exist before their channel negotiation.
                    // accept_feature publishes the wake after proof installation.
                    if owner.leases[context_index(owned.c)]
                        .as_ref()
                        .is_some_and(|lease| supports_channels(&lease.connection))
                        && owner.channel_claims[context_index(owned.c)]
                            .is_none_or(|proof| proof.negotiation_binding != owned.binding)
                    {
                        return Ok((None, None));
                    }
                    owner.next_group_event(&owned, &sent)
                })
                .await?;
            let Some(packet) = queued else {
                return Ok::<_, anyhow::Error>((false, due));
            };
            let hint = SentHints::key(&packet)?;
            // Do not queue a stale packet behind an intervening exchange.
            // If ingress won, reselect after the permit becomes available.
            let Ok(_permit) = handle.group_turn.try_acquire() else {
                return Ok((false, Some(Instant::now())));
            };
            let _count = handle.resources.group_started();
            transfer(handle, connection, link, packet).await?;
            if let Some(id) = hint {
                hints.remember(id);
            }
            Ok((true, None))
        };
        match tokio::time::timeout_at(link.deadline.into(), turn).await {
            Ok(Ok((false, due))) => {
                failures = 0;
                let next = due.map_or(link.deadline, |at| at.min(link.deadline));
                tokio::select! {
                    _ = connection.closed() => anyhow::bail!("Room link closed"),
                    change = changes.changed() => change.context("Room owner stopped")?,
                    _ = tokio::time::sleep_until(next.into()) => {}
                }
            }
            Ok(Ok((true, _))) => {
                failures = 0;
                // Continue a real backlog without monopolising the shared turn.
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            failure => {
                if handle.diagnostics.enabled() {
                    eprintln!("group_exchange_refused {failure:?}");
                }
                // Simultaneous initiators may both have the only permit. Use
                // distinct delays, capped on a persistent refusal.
                let stagger = if passive { 173 } else { 41 };
                let delay = Duration::from_millis(stagger + (100 << failures.min(5)));
                failures = failures.saturating_add(1);
                tokio::time::sleep_until(link.deadline.min(Instant::now() + delay).into()).await;
            }
        }
    }
}
