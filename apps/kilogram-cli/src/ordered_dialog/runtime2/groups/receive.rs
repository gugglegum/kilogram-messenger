use super::*;
use super::super::group_transfer::SentHints;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

#[derive(Default)]
struct RoomWake {
    next: Option<Instant>,
}

impl RoomWake {
    fn include(&mut self, instant: Option<Instant>) {
        self.next = self.next.into_iter().chain(instant).min();
    }
}

#[cfg(all(test, windows))]
mod tests;

impl Owner2 {
    pub(super) fn reconcile_group_deadlines(
        &mut self,
        record: &Record,
        wall: u64,
    ) -> Result<Option<Record>> {
        self.reconcile_with_schedule(record, wall, &mut RoomWake::default())
    }

    fn reconcile_with_schedule(
        &mut self,
        record: &Record,
        wall: u64,
        wake: &mut RoomWake,
    ) -> Result<Option<Record>> {
        if matches!(record.phase, Phase::Conflict | Phase::Retiring) {
            return Ok(None);
        }
        // Derive the next wake from the very records used for reconciliation.
        // Do not reopen every protected room for a second scheduling pass.
        let legacy = record.pending.as_ref().map(|p| p.offer.data.expires);
        let incoming = self.scoped_incoming(record)?.map(|p| p.offer.header().expires);
        let state = if incoming.is_none() || record.phase == Phase::Active {
            self.scoped_room_for(record)?
        } else {
            None
        };
        let invite = incoming.or_else(|| state.as_ref()?.pending().map(|p| p.offer.header().expires));
        let bind = state.as_ref().filter(|_| record.phase == Phase::Active)
            .and_then(|s| s.pending_bind()).map(|p| p.expires);
        wake.include(owner_idle::wall_deadline(
            [legacy, invite, bind].into_iter().flatten().chain(record.debts.iter().map(|d| d.expires)),
            wall,
        ));
        let expired_legacy_invite = legacy.is_some_and(|at| at <= wall);
        let expired_scoped_invite = invite.is_some_and(|at| at <= wall);
        let expired_scoped_bind = bind.is_some_and(|at| at <= wall);
        let expired_invite = expired_legacy_invite || expired_scoped_invite;
        let mut expired: Vec<_> = record
            .debts
            .iter()
            .filter(|debt| debt.expires <= wall)
            .copied()
            .collect();
        let mut retained = Vec::new();
        for debt in expired.drain(..) {
            let packet = self.repository.group_packet(record.id(), debt.wire_id)?;
            if !matches!(packet.data.payload, Payload::Reaction { .. } | Payload::ChannelReaction { .. }) {
                retained.push(debt);
            }
        }
        let expired = retained;
        if expired.is_empty() && !expired_invite && !expired_scoped_bind {
            return Ok(None);
        }
        let recorded = self.repository.account_profile()?.wall_high_water;
        ensure!(
            wall >= self.group_clock_floor(recorded),
            "ClockBlocked: часы раньше последней подтверждённой операции"
        );
        let mut next = Change::edit(record.clone())?;
        for debt in expired {
            self.finish_group_delivery(&mut next, debt, Delivery::Expired)?;
        }
        if expired_invite {
            if matches!(next.apply.record.phase, Phase::Joining | Phase::Invited) {
                self.end_group(&mut next, Phase::Closed)?;
            } else {
                next.apply.record.pending = None;
            }
        }
        if next.apply.record.phase == Phase::Active && (expired_scoped_invite || expired_scoped_bind) {
            let mut work = self.group_protect(record.id())?;
            let identity = work.scoped_identity_mut().context("Scoped room control snapshot")?;
            if expired_scoped_invite { identity.set_pending(None); }
            if expired_scoped_bind { identity.set_bind(None); }
            next.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        }
        self.save_group(next)?;
        Ok(Some(
            self.repository
                .group_record(record.id())?
                .context("Group deadline record missing")?,
        ))
    }

    pub(in crate::ordered_dialog::runtime2) fn group_outgoing(
        &mut self,
        link: &Link2,
    ) -> Result<Option<Packet>> {
        self.select_group_outgoing(link, None, &mut RoomWake::default())
    }

    pub(in crate::ordered_dialog::runtime2) fn next_group_event(
        &mut self, link: &Link2, sent: &SentHints,
    ) -> Result<(Option<Packet>, Option<Instant>)> {
        let mut wake = RoomWake::default();
        let packet = self.select_group_outgoing(link, Some(sent), &mut wake)?;
        Ok((packet, wake.next))
    }

    fn select_group_outgoing(
        &mut self, link: &Link2, sent: Option<&SentHints>, wake: &mut RoomWake,
    ) -> Result<Option<Packet>> {
        let (snapshot, authority) = self.group_link_authority(link)?;
        let target = peer(&authority.peers[usize::from(1 - snapshot.head.role)]);
        if self.leases[context_index(link.c)].as_ref().is_some_and(|lease| {
            super::super::group_transfer::supports_channels(&lease.connection)
        }) {
            self.check_channel_claims(link, &snapshot, &authority)?;
        }
        let turn = self.group_cursor[context_index(link.c)];
        if let Some(sent) = sent {
            // Check both alternating disclosure slots before parking. No turn
            // counter is advanced by a timer on an event link.
            for _ in 0..2 {
                let Some(packet) = self.scoped_disclosure_packet(link.c, target)? else { break; };
                if !sent.seen(&packet)? {
                    return Ok(Some(packet));
                }
            }
            if let Some(packet) = self.scoped_control_for(link.c, target, snapshot.context_ref, Some(sent))? {
                return Ok(Some(packet));
            }
        } else if turn % 4 == 0 {
            let control = if turn / 4 % 2 == 0 {
                match self.scoped_disclosure_packet(link.c, target)? {
                    Some(packet) => Some(packet),
                    None => self.scoped_pending_packet(link.c, target, snapshot.context_ref)?,
                }
            } else {
                match self.scoped_pending_packet(link.c, target, snapshot.context_ref)? {
                    Some(packet) => Some(packet),
                    None => self.scoped_disclosure_packet(link.c, target)?,
                }
            };
            if let Some(control) = control {
                self.group_cursor[context_index(link.c)] = turn.wrapping_add(1);
                return Ok(Some(control));
            }
        }
        self.group_outgoing_with_link(link.c, target, Some(link), sent, wake)
    }

    #[cfg(all(test, windows))]
    fn group_outgoing_for(&mut self, context: u8, target: Peer) -> Result<Option<Packet>> {
        self.group_outgoing_with_link(context, target, None, None, &mut RoomWake::default())
    }

    fn group_outgoing_with_link(&mut self, context: u8, target: Peer, link: Option<&Link2>, sent: Option<&SentHints>, wake: &mut RoomWake) -> Result<Option<Packet>> {
        let wall = now()?;
        let mut hint = None;
        let mut records = self.repository.group_records()?;
        let starting = &mut self.group_cursor[context_index(context)];
        *starting = starting.wrapping_add(1);
        if records.is_empty() {
            return Ok(None);
        }
        let turn = *starting;
        if turn % 4 == 1
            && let Some(link) = link.filter(|link| db::scoped_context_index(link.c).is_none())
            && let Some(packet) = self.legacy_preparation_packet(
                link, target, &records[(turn / 8) % records.len()], ((turn / 8) / records.len()) * 2 + (turn / 4) % 2,
            )?
        {
            return Ok(Some(packet));
        }
        let hint_turn = sent.is_none() && turn % 8 == 0;
        let file_protocol = self.leases[context_index(context)].as_ref().is_some_and(|lease| {
            super::super::group_transfer::supports_group_files(&lease.connection)
        });
        let channel_protocol = self.leases[context_index(context)].as_ref().is_some_and(|lease| {
            super::super::group_transfer::supports_channels(&lease.connection)
        });
        let revisions_protocol = self.leases[context_index(context)].as_ref().is_some_and(|lease| {
            super::super::group_transfer::supports_revisions(&lease.connection)
        });
        let offset = (if hint_turn { turn / 8 } else { turn }) % records.len();
        records.rotate_left(offset);
        for record in records {
            // A removed member has no outgoing room work. Its retained
            // carrier is available for authenticated inbound replay.
            if record.phase == Phase::Removed {
                continue;
            }
            if let Some((_, notice)) = self.scoped_removed_on(&record, context, None, wall)? {
                return Ok(Some(notice));
            }
            let Some(target) = self.room_peer_on(&record, context, target)? else { continue };
            if record.kind()? == Kind::Channel && !channel_protocol {
                continue;
            }
            if matches!(record.phase, Phase::Conflict | Phase::Retiring) {
                continue;
            }
            if self.reconcile_with_schedule(&record, wall, wake)?.is_some() {
                return Ok(None);
            }
            if sent.is_some() {
                // Both paths multiplex several pending pieces across turns.
                let preparing = db::scoped_context_index(context).is_none()
                    && self.repository.recovery_continuity_ready()
                    && record.phase == Phase::Active && !record.current_scoped()?
                    && (target == record.creator() || self.group_self_for(&record)? == record.creator())
                    && self.repository.legacy_room_local_seat(record.id())?
                        .is_some_and(|seat| seat.request.data.head == record.head);
                let awaiting_reader = record.kind()? == Kind::Channel && record.creator() == target
                    && (record.debts.iter().any(|debt| debt.target == target && wall < debt.expires)
                        || self.repository.reactions_layout()?.upgrade.is_some()
                            && self.repository.channel_reaction_pending(record.id())?.1.is_some());
                if preparing || awaiting_reader {
                    wake.include(Some(Instant::now() + Duration::from_millis(350)));
                }
            }
            let record = if self.materialize_room_reaction(&record)? {
                self.repository.group_record(record.id())?.context("Reaction room record")?
            } else {
                record
            };
            if record.kind()? == Kind::Channel {
                if !revisions_protocol && self.repository.revisions_required(db::revisions::Location::Group(record.id()), [0; 32])? {
                    continue;
                }
                if let Some(packet) = self.channel_outgoing_for(&record, target, wall, Some(context))? {
                    if let Some(sent) = sent && sent.seen(&packet)? { continue; }
                    if self.room_reply_route(context, &packet.data.payload)? && self.room_reaction_route(context, &packet.data.payload)? {
                        return Ok(Some(packet));
                    }
                }
                continue;
            }
            let application_allowed = (file_protocol || !self.repository.group_has_file_epoch(record.id(), record.head)?)
                && (revisions_protocol || !self.repository.revisions_required(db::revisions::Location::Group(record.id()), record.head.id)?);
            let selected = record
                .debts
                .iter()
                .find(|debt| debt.target == target && debt.membership)
                .or_else(|| {
                    record.debts.iter().find(|debt| {
                        debt.target == target
                            && record.phase == Phase::Active
                            && application_allowed
                            && debt.head == record.head
                            && !hint_turn
                            && !debt.awaiting_parent
                    })
                })
                .or_else(|| {
                    record.debts.iter().find(|debt| {
                        debt.target == target
                            && record.phase == Phase::Active
                            && application_allowed
                            && debt.head == record.head
                            && !hint_turn
                            && debt.awaiting_parent
                    })
                })
                .copied();
            let Some(debt) = selected else {
                if (hint_turn || sent.is_some())
                    && hint.is_none()
                    && (record.phase == Phase::Active || record.closure.is_some())
                    && record
                        .roster
                        .iter()
                        .any(|member| member.data.peer == target)
                {
                    let candidate = self.group_packet(
                        record.id(),
                        record.head,
                        target.device,
                        Payload::HeadHint {
                            ancestors: retained_group_ancestors(&record)?,
                        },
                    )?;
                    if let Some(sent) = sent && sent.seen(&candidate)? { continue; }
                    hint = Some(candidate);
                }
                continue;
            };
            let packet = self.repository.group_packet(record.id(), debt.wire_id)?;
            if !self.room_reply_route(context, &packet.data.payload)? || !self.room_reaction_route(context, &packet.data.payload)? { continue; }
            if matches!(packet.data.payload, Payload::Reaction { .. })
                && !self.reaction_retry_allowed(context, record.id(), &debt, wall)
            {
                continue;
            }
            if let Some(event) = debt.event
                && let Some(mut history) = self.repository.group_event(record.id(), event)?
                && let Some((_, state)) = history
                    .deliveries
                    .iter_mut()
                    .find(|(peer, _)| *peer == target)
                && *state == Delivery::Queued
            {
                *state = Delivery::Unknown;
                let mut next = Change::edit(record)?;
                next.apply.history.push(history);
                self.save_group(next)?;
            }
            return Ok(Some(packet));
        }
        Ok(hint)
    }

    pub(in crate::ordered_dialog::runtime2) fn group_ingest(
        &mut self,
        link: &Link2,
        packet: Packet,
    ) -> Result<Option<Packet>> {
        self.group_ingest_with_turn(link, packet, None)
    }

    pub(in crate::ordered_dialog::runtime2) fn group_ingest_with_turn(
        &mut self, link: &Link2, packet: Packet, permit: Option<&super::super::recovery_readout::StreamTurn>,
    ) -> Result<Option<Packet>> {
        let direct_peer = self.group_link(link)?;
        if let Payload::ScopedControl { control } = &packet.data.payload {
            if let Some(reply) = self.receive_legacy_preparation(link, direct_peer, &packet, control, permit)? {
                return Ok(reply);
            }
            return self.receive_scope_control(link, direct_peer, &packet, control);
        }
        if let Payload::ScopedDisclosure { control } = &packet.data.payload {
            self.receive_scope_disclosure(link, direct_peer, &packet, control)?;
            return Ok(None);
        }
        let from = if let Some(record) = self.repository.group_record(packet.data.group)? {
            let removal = if let Payload::Receipt { wire_id, .. } = &packet.data.payload {
                self.scoped_removed_on(&record, link.c, Some(*wire_id), now()?)?
            } else {
                None
            };
            if let Some((removed, _)) = removal { removed } else {
                self.room_peer_on(&record, link.c, direct_peer)?.context("Missing confirmed room carrier")?
            }
        } else {
            ensure!(db::scoped_context_index(link.c).is_none(), "A scoped room invite requires confirmed private admission");
            direct_peer
        };
        let revision_protocol = self.leases[context_index(link.c)].as_ref().is_some_and(|lease| {
            super::super::group_transfer::supports_revisions(&lease.connection)
        });
        ensure!(self.room_reply_route(link.c, &packet.data.payload)?, "Reply requires a current negotiated room carrier");
        ensure!(self.room_reaction_route(link.c, &packet.data.payload)?, "Reaction requires a current negotiated room carrier");
        let location = db::revisions::Location::Group(packet.data.group);
        if !revision_protocol {
            ensure!(!matches!(&packet.data.payload, Payload::Revision { .. }) &&
                !matches!(&packet.data.payload, Payload::ChannelPublication { header, .. }
                    if header.data.kind == channel::PublicationKind::Revision),
                "Revision requires its negotiated ALPN");
            if self.packet_kind(&packet)? == Kind::Channel {
                ensure!(!self.repository.revisions_required(location, [0; 32])?, "Для канала нужна версия с редакциями");
            } else if matches!(&packet.data.payload, Payload::Text { .. } | Payload::File { .. }) {
                ensure!(!self.repository.revisions_required(location, packet.data.head.id)?, "Для этой эпохи нужна версия с редакциями");
            }
        }
        if self.packet_kind(&packet)? == Kind::Channel {
            ensure!(
                self.leases[context_index(link.c)].as_ref().is_some_and(|lease| {
                    super::super::group_transfer::supports_channels(&lease.connection)
                }),
                "Channel frame requires a channel link"
            );
            self.check_channel_link(link)?;
            if matches!(&packet.data.payload, Payload::ChannelPublication { header, .. }
                if header.data.kind == channel::PublicationKind::File)
            {
                let (snapshot, policy) = self.file_link(link)?;
                self.check_group_file_policy(link, &snapshot, &policy)?;
            }
        }
        if matches!(&packet.data.payload, Payload::File { .. } | Payload::Text { .. }) {
            let file_protocol = self.leases[context_index(link.c)].as_ref().is_some_and(|lease| {
                super::super::group_transfer::supports_group_files(&lease.connection)
            });
            if matches!(&packet.data.payload, Payload::File { .. }) {
                ensure!(file_protocol, "Group file on legacy ALPN");
                let (snapshot, policy) = self.file_link(link)?;
                self.current_group_feature(&snapshot, &policy)?;
            } else {
                ensure!(file_protocol || !self.repository.group_has_file_epoch(packet.data.group, packet.data.head)?,
                    "Group application epoch needs a compatible link");
            }
        }
        self.group_ingest_from(from, packet)
    }

    fn packet_kind(&self, packet: &Packet) -> Result<Kind> {
        if let Some(record) = self.repository.group_record(packet.data.group)? {
            return Ok(record.kind()?);
        }
        match &packet.data.payload {
            Payload::Invite(offer) => Ok(Kind::from_genesis(&offer.data.genesis)?),
            _ => Ok(Kind::Group),
        }
    }

    fn group_ingest_from(&mut self, from: Peer, packet: Packet) -> Result<Option<Packet>> {
        let prior = self.repository.group_record(packet.data.group)?;
        let own = if let Some(record) = &prior { self.group_self_for(record)? } else { self.group_self()? };
        let kind = self.packet_kind(&packet)?;
        packet.verify(from.device, kind.frame(), group::MAX_CONTROL)?;
        let wire_id = group::frame_id(&packet)?;
        let Message {
            group: id,
            head,
            target,
            payload,
        } = packet.data;
        ensure!(
            target == own.device
                || target == [0; 32]
                    && matches!(payload, Payload::Text { .. } | Payload::File { .. } | Payload::Revision { .. }
                        | Payload::Reply { .. } | Payload::ReplyRevision { .. } | Payload::Reaction { .. } | Payload::Advance(_)
                        | Payload::ChannelPublication { .. }),
            "Group frame recipient"
        );
        let record = self.repository.group_record(id)?;
        if kind == Kind::Channel {
            let publisher = match &record {
                Some(record) => record.creator(),
                None => match &payload {
                    Payload::Invite(offer) => offer.data.genesis.data.creator,
                    _ => anyhow::bail!("Unknown channel"),
                },
            };
            ensure!(from == publisher || own == publisher, "Channel carrier is not the publisher");
            let publisher_only = matches!(payload,
                Payload::Invite(_) | Payload::Welcome { .. } | Payload::Advance(_)
                | Payload::RelayAdvance(_) | Payload::Removed { .. } | Payload::Closed(_)
                | Payload::ChannelPublication { .. } | Payload::ChannelPrefix(_) | Payload::ChannelSkip(_)
                | Payload::ChannelWindowExhausted(_)
            );
            ensure!(!publisher_only || from == publisher, "Only the publisher may issue this channel frame");
            ensure!(!matches!(payload, Payload::Readiness { .. } | Payload::Text { .. } | Payload::File { .. }
                | Payload::Revision { .. } | Payload::Reply { .. } | Payload::ReplyRevision { .. } | Payload::Reaction { .. }),
                "Group-only frame in a channel");
            match payload {
                Payload::ChannelReaction { event, step, ref ciphertext } => {
                    return self.receive_channel_reader_reaction(record.context("Unknown reaction channel")?,
                        from, head, wire_id, event, step, ciphertext);
                }
                Payload::ChannelReactionStatus { event, wire_id, request } => {
                    return self.channel_reader_readback(&record.context("Unknown reader status channel")?, from, head, wire_id, event, request);
                }
                Payload::ReactionReceipt(receipt) => {
                    self.acknowledge_reader_reaction(record.context("Unknown reader receipt channel")?, from, head, receipt)?;
                    return Ok(None);
                }
                _ => ()
            }
            if let Payload::ChannelCursor(cursor) = &payload {
                ensure!(cursor.head == head, "Channel cursor and frame head differ");
                self.receive_channel_cursor(record.context("Unknown channel cursor")?, from, *cursor)?;
                return Ok(None);
            }
            if let Payload::ChannelWindowExhausted(window) = &payload {
                ensure!(window.requested == head, "Channel window and frame head differ");
                self.receive_channel_window(record.context("Unknown channel window")?, *window)?;
                return Ok(None);
            }
            if let (Some(record), Payload::ChannelPublication { header, .. }) = (&record, &payload)
                && let Some(delivery) = self.channel_publication_receipt(record, header, wire_id)?
            {
                return self.receipt(id, head, from, wire_id, delivery);
            }
        } else {
            ensure!(!matches!(payload, Payload::ChannelPublication { .. } | Payload::ChannelPrefix(_)
                | Payload::ChannelSkip(_) | Payload::ChannelCursor(_) | Payload::ChannelWindowExhausted(_)
                | Payload::ChannelReaction { .. } | Payload::ChannelReactionStatus { .. }),
                "Channel frame outside a channel");
        }
        if record
            .as_ref()
            .is_some_and(|record| record.phase == Phase::Retiring)
            || record.is_none() && self.repository.group_retired(id)?
        {
            return Ok(None);
        }
        if let Payload::HeadHint { ancestors } = payload {
            if kind == Kind::Channel {
                return Ok(None);
            }
            return self.group_catch_up(record, own, from, head, &ancestors);
        }
        if record
            .as_ref()
            .is_some_and(|record| record.phase == Phase::Conflict)
        {
            return Ok(None);
        }
        if let Payload::Receipt { .. } | Payload::ReactionReceipt(_) = payload {
            let (wire_id, delivery) = match &payload {
                Payload::Receipt { wire_id, delivery } => (*wire_id, *delivery),
                Payload::ReactionReceipt(receipt) => (receipt.wire_id, receipt.delivery),
                _ => unreachable!("receipt frames"),
            };
            if let Some(record) = record
                && let Some(debt) = record
                    .debts
                    .iter()
                    .find(|debt| {
                        debt.wire_id == wire_id && debt.head == head && debt.target == from
                    })
                    .copied()
            {
                ensure!(
                    matches!(
                        delivery,
                        Delivery::Stored | Delivery::AwaitingParent | Delivery::EpochChanged
                    ),
                    "Group delivery receipt state"
                );
                let sent = self.repository.group_packet(id, wire_id)?;
                if let Payload::ReactionReceipt(receipt) = &payload {
                    let Some(event) = debt.event else { anyhow::bail!("Missing reaction receipt event") };
                    let row = self.repository.group_event(id, event)?.context("Missing reaction receipt source")?;
                    ensure!(matches!(sent.data.payload, Payload::Reaction { .. }) && receipt.event == event
                        && row.event.header().request == receipt.request, "Reaction receipt binding");
                } else {
                    ensure!(delivery == Delivery::EpochChanged || !matches!(sent.data.payload, Payload::Reaction { .. }),
                        "Reaction requires a typed receipt");
                }
                let mut change = Change::edit(record)?;
                if delivery == Delivery::AwaitingParent {
                    let event = debt
                        .event
                        .context("Group control receipt cannot wait for an event")?;
                    if debt.awaiting_parent {
                        return Ok(None);
                    }
                    let persisted = change
                        .apply
                        .record
                        .debts
                        .iter_mut()
                        .find(|entry| **entry == debt)
                        .context("Group debt changed")?;
                    persisted.awaiting_parent = true;
                    change.apply.delivery.push(store::HistoryDelivery {
                        event,
                        target: debt.target,
                        result: delivery,
                        effect: None,
                    });
                } else {
                    self.finish_group_delivery(&mut change, debt, delivery)?;
                    if let Payload::ReactionReceipt(receipt) = &payload
                        && let Some(update) = change.apply.delivery.last_mut()
                    {
                        update.effect = receipt.effect;
                    }
                }
                self.save_group(change)?;
            }
            return Ok(None);
        }
        if let Some(seen) = record
            .as_ref()
            .and_then(|record| record.seen.iter().find(|seen| seen.wire_id == wire_id))
        {
            let mut delivery = seen.delivery;
            if delivery == Delivery::AwaitingParent
                && let Some(event) = seen.event
            {
                self.release_group_gaps(id)?;
                if let Some(row) = self.repository.group_event(id, event)?
                    && !row.waiting
                {
                    delivery = Delivery::Stored;
                }
            }
            if let Payload::Reaction { event, .. } = payload {
                return self.group_reaction_receipt(id, head, from, wire_id, event, delivery);
            }
            return self.receipt(id, head, from, wire_id, delivery);
        }
        if let Payload::DecisionEvidence(decision) = &payload {
            let record = record
                .as_ref()
                .context("Group evidence for an unknown group")?;
            ensure!(
                group_evidence_continues(record, decision, own, from),
                "Group evidence requires both continuing members"
            );
        }
        let is_reaction = matches!(payload, Payload::Reaction { .. });
        let payload = match payload {
            Payload::DecisionEvidence(group::Decision::Commit(commit)) => {
                Payload::RelayAdvance(commit)
            }
            Payload::DecisionEvidence(group::Decision::Close(close)) => Payload::Closed(close),
            other => other,
        };
        let decision = match &payload {
            Payload::Advance(commit) | Payload::RelayAdvance(commit) => {
                Some(group::Decision::Commit(commit.clone()))
            }
            Payload::Closed(close) => Some(group::Decision::Close(close.clone())),
            _ => None,
        };
        if let (Some(record), Some(decision)) = (&record, decision)
            && let Some(reply) = self.compare_group_decision(record, from, head, decision)?
        {
            return Ok(Some(reply));
        }
        let (mut change, event, delivery) = match payload {
            Payload::Invite(offer) => {
                self.check_offer(id, head, &offer)?;
                ensure!(
                    from == offer.data.genesis.data.creator && own == offer.data.target,
                    "Group invitation participants"
                );
                let mut next = match record {
                    Some(record) => {
                        ensure!(
                            record.opening().ok() == Some(&offer.data.genesis)
                                && record.closure.is_none()
                                && head.epoch >= record.head.epoch
                                && matches!(
                                    record.phase,
                                    Phase::Removed
                                        | Phase::Closed
                                        | Phase::Invited
                                        | Phase::Joining
                                ),
                            "Group invitation conflicts with existing membership"
                        );
                        Change::edit(record)?
                    }
                    None => {
                        ensure!(
                            self.repository.group_records()?.len() < db::groups::RECORD_LIMIT,
                            "Места для группы нет. Удалите завершённый архив"
                        );
                        let mut next = Change::new(fresh(offer.data.genesis.clone(), head));
                        if kind == Kind::Channel {
                            next.channel.state = Some(channels::initial_channel(&next.apply.record)?);
                        }
                        next
                    }
                };
                let wall = now()?;
                ensure!(
                    next.apply.record.pending.as_ref().is_none_or(
                        |pending| pending.offer == offer || pending.offer.data.expires <= wall
                    ),
                    "Another invitation is pending"
                );
                next.apply.record.head = head;
                next.apply.record.pending = Some(Pending {
                    offer,
                    ready: Default::default(),
                    join: None,
                });
                next.apply.record.local = None;
                next.apply.record.phase = Phase::Invited;
                next.apply.secrets = SecretChange::Remove;
                if kind == Kind::Channel {
                    next.channel.windows = Some(Default::default());
                }
                (next, None, Delivery::Stored)
            }
            other => {
                let record = record.context("Group frame for an unknown group")?;
                let mut next = Change::edit(record)?;
                let mut event = None;
                let mut delivery = Delivery::Stored;
                match other {
                    Payload::ScopedControl { .. } | Payload::ScopedDisclosure { .. } =>
                        anyhow::bail!("A private scoped control packet requires a selected Direct link"),
                    Payload::Readiness { invitation } => {
                        self.check_offer(id, head, &invitation)?;
                        let record = &mut next.apply.record;
                        ensure!(
                            record.phase == Phase::Active
                                && record.head == head
                                && record.opening().ok() == Some(&invitation.data.genesis)
                                && invitation.data.audience.contains(&own),
                            "Group readiness scope"
                        );
                        self.group_known(&invitation.data.audience)?;
                        if from == record.creator() && from != own {
                            let response = self.group_packet(
                                id,
                                head,
                                from.device,
                                Payload::Readiness { invitation },
                            )?;
                            next.queue(response, &[from], None, true)?;
                        } else {
                            ensure!(
                                record.creator() == own
                                    && record.roster.iter().any(|leaf| leaf.data.peer == from),
                                "Readiness source"
                            );
                            let pending = record
                                .pending
                                .as_mut()
                                .context("Group readiness without an invitation")?;
                            ensure!(pending.offer == invitation, "Readiness invitation mismatch");
                            if !pending.ready.contains(&from.device) {
                                pending.ready.push(from.device)?;
                            }
                            self.finish_group_add(&mut next)?;
                        }
                    }
                    Payload::Join {
                        invitation,
                        leaf,
                        package,
                    } => {
                        let record = &mut next.apply.record;
                        let creator = record.creator();
                        ensure!(
                            record.phase == Phase::Active
                                && record.head == head
                                && creator == own,
                            "Group Join scope"
                        );
                        let pending = record
                            .pending
                            .as_mut()
                            .context("Join has no pending invitation")?;
                        ensure!(
                            pending.offer.data.id == invitation
                                && pending.offer.data.target == from
                                && pending.offer.data.expires > now()?
                                && leaf.data.group == id
                                && leaf.data.peer == from
                                && leaf.data.invitation == invitation,
                            "Group Join binding"
                        );
                        kind.check_leaf(id, creator, &leaf)?;
                        if let Some((old_leaf, old_package)) = &pending.join {
                            ensure!(
                                old_leaf == &leaf && old_package == &package,
                                "Conflicting Group Join"
                            );
                        } else {
                            pending.join = Some((leaf, package));
                            pending.ready.push(from.device)?;
                        }
                        self.finish_group_add(&mut next)?;
                    }
                    Payload::Decline { invitation } => {
                        let record = &mut next.apply.record;
                        ensure!(
                            record.creator() == own
                                && record.head == head
                                && record.pending.as_ref().is_some_and(|pending| pending
                                    .offer
                                    .data
                                    .id
                                    == invitation
                                    && pending.offer.data.target == from),
                            "Group decline scope"
                        );
                        record.pending = None;
                    }
                    Payload::Welcome {
                        transition,
                        welcome,
                    } => {
                        let record = &next.apply.record;
                        let pending = record
                            .pending
                            .as_ref()
                            .context("Welcome without accepted invitation")?;
                        let leaf = record
                            .local
                            .as_ref()
                            .context("Welcome without local KeyPackage")?;
                        let body = &transition.data;
                        ensure!(
                            from == record.origin.first_known_creator()
                                && record.phase == Phase::Joining
                                && record.head == body.parent
                                && pending.offer.data.id == leaf.data.invitation
                                && pending.offer.data.expires > now()?
                                && body.change
                                    == (group::Change::Add {
                                        invitation: pending.offer.data.id,
                                        member: leaf.data.id
                                    }),
                            "Welcome invitation binding"
                        );
                        self.check_transition(kind, false, &record, from, &transition)?;
                        let actual: BTreeSet<_> =
                            body.roster.iter().map(|member| member.data.peer).collect();
                        ensure!(
                            actual == pending.offer.data.audience.iter().copied().collect(),
                            "Welcome audience changed"
                        );
                        self.conversation_known(record, &pending.offer.data.audience)?;
                        let work = self.group_protect(id)?;
                        work.welcome(&welcome, from, leaf, body.head, &body.roster)?;
                        self.install_group_epoch(&mut next, body)?;
                        self.retain_group_transition(&mut next, transition)?;
                        next.apply.record.phase = Phase::Active;
                        next.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
                    }
                    Payload::Advance(transition) | Payload::RelayAdvance(transition) => {
                        let creator = next.apply.record.creator_at(transition.data.parent);
                        ensure!(transition.data.parent == head, "Group Commit route");
                        self.check_transition(kind, next.apply.record.current_scoped()?, &next.apply.record, creator, &transition)?;
                        let body = &transition.data;
                        let record = &next.apply.record;
                        if from != creator {
                            ensure!(
                                record.roster.iter().any(
                                    |leaf| leaf.data.peer == from && body.roster.contains(leaf)
                                ),
                                "Relay must be a continuing member"
                            );
                        }
                        if self.group_child(record, body.parent)?.is_none() {
                            ensure!(
                                matches!(record.phase, Phase::Active | Phase::Left)
                                    && record.head == body.parent,
                                "Group Commit has a missing parent"
                            );
                            self.verify_group_roster_change(record, body)?;
                            let active = record.phase == Phase::Active;
                            if !self.channel_can_install(&mut next, &group::Decision::Commit(transition.clone()))? {
                                if !next.channel.epochs.is_empty() || next.apply.record.phase == Phase::Conflict {
                                    self.save_group(next)?;
                                }
                                return Ok(None);
                            }
                            if active {
                                let mut work = self.group_protect(id)?;
                                if let Some(identity) = work.scoped_identity_mut() {
                                    identity.apply_transition(kind, creator, body)?;
                                }
                                work.advance(creator, body)?;
                                next.apply.secrets =
                                    SecretChange::Replace(work.snapshot()?.to_vec());
                            } else {
                                ensure!(
                                    next.apply.record
                                        .local
                                        .as_ref()
                                        .is_some_and(|local| body.roster.contains(local)),
                                    "Leaving member needs a removal witness"
                                );
                                if let Some(mut identity) = self.scoped_room_for(&next.apply.record)? {
                                    identity.apply_transition(kind, creator, body)?;
                                    next.apply.secrets = SecretChange::Replace(super::super::scoped_rooms::store_terminal(identity)?);
                                }
                            }
                            self.install_group_epoch(&mut next, body)?;
                            self.retain_group_transition(&mut next, transition)?;
                        }
                    }
                    application @ (Payload::Text { .. } | Payload::Reply { .. }) => {
                        let (reply, event_id, ciphertext) = match application {
                            Payload::Text { event, ciphertext } => (false, event, ciphertext),
                            Payload::Reply { event, ciphertext } => (true, event, ciphertext),
                            _ => unreachable!("group text payload dispatch"),
                        };
                        let record = &next.apply.record;
                        ensure!(
                            record.phase == Phase::Active,
                            "Group text received after local leave"
                        );
                        let sender = record
                            .roster
                            .iter()
                            .find(|leaf| leaf.data.peer == from)
                            .context("Group sender is not a member")?;
                        if head != record.head {
                            ensure!(
                                head.epoch < record.head.epoch,
                                "Group epoch catch-up required"
                            );
                            delivery = Delivery::EpochChanged;
                        } else if let Some(existing) = self.repository.group_event(id, event_id)? {
                            ensure!(
                                (if reply { matches!(&existing.event, Application::Reply(_)) }
                                    else { matches!(&existing.event, Application::Text(_)) })
                                    && existing.event.header().author == from.device
                                    && existing.event.header().head == head,
                                "Group event ID/author"
                            );
                            delivery = if existing.waiting {
                                Delivery::AwaitingParent
                            } else {
                                Delivery::Stored
                            };
                        } else {
                            let work = self.group_protect(id)?;
                            let domain = if kind == Kind::Channel { channel::PUBLICATION } else { group::EVENT };
                            let opened = if reply { Application::Reply(work.decrypt_reply(sender, head, &ciphertext, false)?) }
                                else { Application::Text(work.decrypt_in(sender, head, &ciphertext, domain)?) };
                            ensure!(opened.id()? == event_id, "Group event digest");
                            let text = opened.text().context("Group application text")?;
                            ensure!(
                                !text.trim().is_empty() && text.len() <= group::MAX_TEXT,
                                "Group application text limit"
                            );
                            let application_header = opened.header();
                            if self.repository.group_sequence_at(id, head, application_header.member, application_header.sequence)?.is_some() {
                                next.apply.record.phase = Phase::Conflict;
                                self.save_group(next)?;
                                anyhow::bail!("Conflicting signed group event sequence");
                            }
                            if let Some(frontier) = record
                                .frontier
                                .iter()
                                .find(|entry| entry.member == application_header.member)
                            {
                                ensure!(
                                    application_header.sequence > frontier.sequence,
                                    "Group author sequence replay"
                                );
                                ensure!(
                                    application_header.sequence - frontier.sequence <= 64,
                                    "Group author gap limit"
                                );
                            } else {
                                ensure!(application_header.sequence <= 64, "Group first sequence bound");
                            }
                            let height = self.group_event_height(id, opened.header())?;
                            delivery = if height.is_some() {
                                Delivery::Stored
                            } else {
                                Delivery::AwaitingParent
                            };
                            store_event(&mut next, event_id, opened, height, Default::default())?;
                            next.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
                        }
                        event = Some(event_id);
                    }
                    Payload::File { event: id, ciphertext } => {
                        delivery = self.receive_group_file(&mut next, from, head, id, &ciphertext)?;
                        event = Some(id);
                    }
                    Payload::Revision { event: revision_id, ciphertext } => {
                        delivery = self.receive_group_revision(&mut next, from, head, revision_id, &ciphertext, false)?;
                        event = Some(revision_id);
                    }
                    Payload::Reaction { event: reaction_id, ciphertext } => {
                        event = Some(reaction_id);
                        delivery = self.receive_group_reaction(&mut next, from, head, reaction_id, &ciphertext)?;
                    }
                    Payload::ReplyRevision { event: revision_id, ciphertext } => {
                        delivery = self.receive_group_revision(&mut next, from, head, revision_id, &ciphertext, true)?;
                        event = Some(revision_id);
                    }
                    Payload::ChannelPublication { header, ciphertext } => {
                        ensure!(header.data.head == head, "Channel publication route");
                        event = Some(self.receive_channel_publication(&mut next, header, wire_id, &ciphertext)?);
                    }
                    Payload::ChannelPrefix(prefix) => {
                        ensure!(prefix.data.parent == head, "Channel prefix route");
                        self.receive_channel_prefix(&mut next, prefix)?;
                        self.save_group(next)?;
                        return Ok(None);
                    }
                    Payload::ChannelSkip(skip) => {
                        ensure!(skip.data.parent == head, "Channel skip route");
                        self.receive_channel_skip(&mut next, skip)?;
                        self.save_group(next)?;
                        return Ok(None);
                    }
                    Payload::Leave { member } => {
                        self.check_group_leave(&next.apply.record, own, from, head, member)?;
                        if next.apply.record.phase == Phase::Active {
                            self.remove_group_member(&mut next, member)?;
                        }
                    }
                    Payload::Removed {
                        previous,
                        member,
                        commit,
                    } => {
                        let record = &next.apply.record;
                        ensure!(
                            from == record.creator_at(previous)
                                && (record.head == previous
                                    || record.head.epoch < previous.epoch
                                    || record.phase == Phase::Left)
                                && record
                                    .local
                                    .as_ref()
                                    .is_some_and(|leaf| leaf.data.id == member)
                                && commit != [0; 32]
                                && previous.epoch.checked_add(1) == Some(head.epoch)
                                && head.epoch >= record.head.epoch,
                            "Group Remove witness scope"
                        );
                        self.end_group(&mut next, Phase::Removed)?;
                        Self::finish_group_epoch(&mut next, head);
                        if kind == Kind::Channel {
                            next.channel.windows = Some(Default::default());
                        }
                    }
                    Payload::Closed(close) => {
                        if self
                            .group_child(&next.apply.record, close.data.parent)?
                            .is_none()
                        {
                            let record = &next.apply.record;
                            ensure!(
                                matches!(record.phase, Phase::Active | Phase::Left)
                                    && close.data.parent == record.head
                                    && close.data.roster == record.roster,
                                "Group Close needs the preceding Commit"
                            );
                            if !self.channel_can_install(&mut next, &group::Decision::Close(close.clone()))? {
                                if !next.channel.epochs.is_empty() || next.apply.record.phase == Phase::Conflict {
                                    self.save_group(next)?;
                                }
                                return Ok(None);
                            }
                            self.end_group(&mut next, Phase::Closed)?;
                            Self::finish_group_epoch(&mut next, group::closed_head(&close)?);
                            next.apply.record.closure = Some(close);
                        }
                    }
                    Payload::Invite(_)
                    | Payload::Receipt { .. }
                    | Payload::ReactionReceipt(_)
                    | Payload::ChannelReaction { .. }
                    | Payload::ChannelReactionStatus { .. }
                    | Payload::HeadHint { .. }
                    | Payload::DecisionEvidence(_)
                    | Payload::ChannelWindowExhausted(_)
                    | Payload::ChannelCursor(_) => {
                        anyhow::bail!("Unexpected group frame")
                    }
                }
                (next, event, delivery)
            }
        };
        if change.apply.record.seen.len() == store::RECEIPT_LIMIT {
            let old = change
                .apply
                .record
                .seen
                .iter()
                .find(|seen| seen.delivery != Delivery::AwaitingParent)
                .map(|seen| seen.wire_id)
                .context("Group receipt window")?;
            change.apply.record.seen.retain(|seen| seen.wire_id != old);
        }
        change.apply.record.seen.push(Seen {
            wire_id,
            delivery,
            event,
        })?;
        self.save_group(change)?;
        if event.is_some() {
            self.release_group_gaps(id)?;
        }
        if is_reaction && let Some(event) = event {
            return self.group_reaction_receipt(id, head, from, wire_id, event, delivery);
        }
        self.receipt(id, head, from, wire_id, delivery)
    }

    pub(super) fn receipt(
        &self,
        id: Id,
        head: Head,
        from: Peer,
        wire_id: Id,
        delivery: Delivery,
    ) -> Result<Option<Packet>> {
        Ok(Some(self.group_packet(
            id,
            head,
            from.device,
            Payload::Receipt { wire_id, delivery },
        )?))
    }

    fn group_catch_up(
        &mut self,
        record: Option<Record>,
        own: Peer,
        from: Peer,
        advertised: Head,
        ancestors: &[Head],
    ) -> Result<Option<Packet>> {
        let Some(record) = record.filter(|record| {
            (matches!(record.phase, Phase::Active | Phase::Conflict)
                || record.phase == Phase::Closed && record.closure.is_some())
        }) else {
            return Ok(None);
        };
        let Some(sender) = record.roster.iter().find(|leaf| leaf.data.peer == from) else {
            return Ok(None);
        };
        let remote = std::iter::once(advertised).chain(ancestors.iter().copied());
        ensure!(
            remote.clone().all(|head| head.id != [0; 32])
                && remote
                    .clone()
                    .zip(remote.clone().skip(1))
                    .all(|(child, parent)| parent.epoch.checked_add(1) == Some(child.epoch)),
            "Group head locator shape"
        );
        let key = (record.id(), sender.data.id);
        self.group_chain_unavailable.retain(|(id, member)| {
            *id != record.id() || record.roster.iter().any(|leaf| leaf.data.id == *member)
        });
        if record.head == advertised && record.phase != Phase::Conflict {
            self.group_chain_unavailable.remove(&key);
            return Ok(None);
        }
        let local = retained_group_ancestors(&record)?;
        let common = remote
            .clone()
            .find(|head| *head == record.head || local.contains(head));
        if common.is_none() {
            self.group_chain_unavailable.insert(key);
        } else {
            self.group_chain_unavailable.remove(&key);
        }
        let decision = match record.phase {
            Phase::Conflict => {
                let Some(conflict) = &record.conflict else {
                    return Ok(None);
                };
                let parent = conflict.parent();
                let Some(known) = self.group_child(&record, parent)? else {
                    return Ok(None);
                };
                let known_head = decision_head(&known)?;
                let alternate_head = decision_head(conflict)?;
                let remote_contains_known = remote.clone().any(|head| head == known_head);
                if remote_contains_known {
                    Some(conflict.clone())
                } else if remote
                    .clone()
                    .any(|head| head == parent || head == alternate_head)
                {
                    Some(known)
                } else {
                    None
                }
            }
            _ => match common {
                Some(parent) if parent != record.head => self.group_child(&record, parent)?,
                _ => None,
            },
        };
        let Some(decision) = decision else {
            return Ok(None);
        };
        if !group_evidence_continues(&record, &decision, own, from) {
            self.group_chain_unavailable.insert(key);
            return Ok(None);
        }
        Ok(Some(self.group_packet(
            record.id(),
            decision.parent(),
            from.device,
            Payload::DecisionEvidence(decision),
        )?))
    }

    pub(super) fn group_child(&self, record: &Record, parent: Head) -> Result<Option<group::Decision>> {
        if let Some(close) = record
            .closure
            .as_ref()
            .filter(|close| close.data.parent == parent)
        {
            return Ok(Some(group::Decision::Close(close.clone())));
        }
        record
            .transitions
            .iter()
            .find(|row| row.0 == parent)
            .map(|(_, _, digest)| {
                self.repository
                    .group_transition(record.id(), *digest)
                    .map(group::Decision::Commit)
            })
            .transpose()
            .map_err(Into::into)
    }

    fn compare_group_decision(
        &mut self,
        record: &Record,
        from: Peer,
        parent: Head,
        decision: group::Decision,
    ) -> Result<Option<Packet>> {
        let creator = record.creator_at(parent);
        let kind = record.kind()?;
        ensure!(decision.parent() == parent, "Group decision parent");
        match &decision {
            group::Decision::Commit(transition) => {
                self.check_transition(kind, record.scoped_at(transition.data.parent)?, &record, creator, transition)?;
            }
            group::Decision::Close(close) => {
                close.verify(creator.device, kind.terminal(), group::MAX_CONTROL)?;
                ensure!(close.data.group == record.id(), "Group Close identity");
                self.check_group_roster(kind, record.id(), creator, &close.data.roster)?;
                group::closed_head(close)?;
            }
        }
        if from != creator {
            ensure!(
                decision_continues(&decision, from)
                    && record.roster.iter().any(|leaf| leaf.data.peer == from),
                "Relay must be a continuing member"
            );
        }
        let Some(known) = self.group_child(record, parent)? else {
            return Ok(None);
        };
        if decision_head(&known)? == decision_head(&decision)? {
            return Ok(None);
        }
        ensure!(
            known.previous_roster() == decision.previous_roster()
                && record.local.as_ref().is_some_and(
                    |own| exact_continues(&known, own) && exact_continues(&decision, own)
                )
                && record.roster.iter().any(|leaf| leaf.data.peer == from
                    && exact_continues(&known, leaf)
                    && exact_continues(&decision, leaf)),
            "Group decision ancestry"
        );
        let mut next = Change::edit(record.clone())?;
        next.apply.record.phase = Phase::Conflict;
        next.apply.record.conflict = Some(decision);
        self.save_group(next)?;
        Ok(Some(self.group_packet(
            record.id(),
            parent,
            from.device,
            Payload::DecisionEvidence(known),
        )?))
    }

    fn check_group_leave(
        &self,
        record: &Record,
        own: Peer,
        from: Peer,
        head: Head,
        member: Id,
    ) -> Result<()> {
        ensure!(
            record.creator() == own
                && matches!(record.phase, Phase::Active | Phase::Closed)
                && record
                    .roster
                    .iter()
                    .any(|leaf| leaf.data.peer == from && leaf.data.id == member),
            "Group Leave scope or member incarnation"
        );
        if head == record.head {
            return Ok(());
        }
        if record.kind()? == Kind::Channel
            && self.repository.channel_windows(record.id())?.iter()
                .any(|window| window.reader_leaf == member && window.requested == head)
        {
            return Ok(());
        }
        let first = self
            .group_child(record, head)?
            .context("Group Leave outside retained heads")?;
        ensure!(
            first
                .previous_roster()
                .iter()
                .any(|leaf| leaf.data.peer == from && leaf.data.id == member),
            "Group Leave did not bind this member at its origin"
        );
        Ok(())
    }

    fn check_offer(&self, id: Id, head: Head, offer: &Signed<group::Invitation>) -> Result<()> {
        let value = &offer.data;
        let creator = value.genesis.data.creator;
        let kind = Kind::from_genesis(&value.genesis)?;
        offer.verify(creator.device, kind.invitation(), group::MAX_CONTROL)?;
        let wall = now()?;
        ensure!(
            value.genesis.data.group == id
                && value.head == head
                && value.id != [0; 32]
                && value.expires > wall
                && value.expires - wall <= group::INVITATION_TTL
                && value.audience.contains(&creator)
                && value.audience.contains(&value.target)
                && creator != value.target
                && value
                    .audience
                    .iter()
                    .map(|p| p.account)
                    .collect::<BTreeSet<_>>()
                    .len()
                    == value.audience.len(),
            "Group invitation binding"
        );
        Ok(())
    }

    pub(super) fn check_transition(
        &self,
        kind: Kind,
        scoped: bool,
        origin: &Record,
        creator: Peer,
        transition: &Signed<group::Transition>,
    ) -> Result<()> {
        let id = origin.id();
        transition.verify(creator.device, kind.transition(), group::MAX_CONTROL)?;
        let value = &transition.data;
        ensure!(
            id == value.group
                && value.parent.epoch.checked_add(1) == Some(value.head.epoch)
                && (kind == Kind::Channel || value.change != group::Change::ChannelRotate)
                && value.roster.iter().any(|leaf| leaf.data.peer == creator),
            "Group transition scope"
        );
        self.check_group_roster(kind, id, creator, &value.previous_roster)?;
        self.check_group_roster(kind, id, creator, &value.roster)?;
        check_roster_delta(&value.previous_roster, value)?;
        match &value.change {
            group::Change::Add { .. } => ensure!(!scoped, "Scoped Add requires a signed scoped grant"),
            group::Change::ScopedAdd { member, proof, .. } => {
                ensure!(scoped && proof.leaf().data.id == *member && value.roster.contains(proof.leaf()),
                    "Scoped Add proof does not match the admitted leaf");
                proof.verify(kind, id, creator)?;
            }
            group::Change::RecoveredMember { proof } => {
                ensure!(scoped && self.repository.recovery_continuity_ready(), "Возвращение участника недоступно");
                let origin = origin.genesis_digest()?;
                proof.verify(origin, kind, creator, value)?;
            }
            _ => {}
        }
        WorkingMls::check_commit_frame(value)
    }

    fn check_group_roster(&self, kind: Kind, id: Id, creator: Peer, roster: &group::Roster) -> Result<()> {
        ensure!(
            roster.iter().any(|leaf| leaf.data.peer == creator)
                && roster
                    .iter()
                    .map(|leaf| leaf.data.id)
                    .collect::<BTreeSet<_>>()
                    .len()
                    == roster.len()
                && roster
                    .iter()
                    .map(|leaf| leaf.data.peer.account)
                    .collect::<BTreeSet<_>>()
                    .len()
                    == roster.len()
                && roster
                    .iter()
                    .map(|leaf| leaf.data.peer.device)
                    .collect::<BTreeSet<_>>()
                    .len()
                    == roster.len(),
            "Group decision roster"
        );
        for leaf in roster.iter() {
            kind.check_leaf(id, creator, leaf)?;
        }
        Ok(())
    }

    fn verify_group_roster_change(
        &mut self,
        record: &Record,
        transition: &group::Transition,
    ) -> Result<()> {
        ensure!(
            transition.previous_roster == record.roster,
            "Group Commit predecessor roster"
        );
        check_roster_delta(&record.roster, transition)?;
        if matches!(transition.change, group::Change::Add { .. }) {
            self.conversation_known(record,
                &transition
                    .roster
                    .iter()
                    .map(|leaf| leaf.data.peer)
                    .collect::<Vec<_>>(),
            )?;
        }
        Ok(())
    }

    fn finish_group_add(&mut self, change: &mut Change) -> Result<()> {
        let current = &change.apply.record;
        let Some(pending) = &current.pending else {
            return Ok(());
        };
        let Some((leaf, package)) = &pending.join else {
            return Ok(());
        };
        let offer = &pending.offer.data;
        let kind = current.kind()?;
        if kind == Kind::Group && !offer
            .audience
            .iter()
            .all(|peer| pending.ready.contains(&peer.device))
        {
            return Ok(());
        }
        self.conversation_known(current, &offer.audience)?;
        self.require_channel_revision_audience(current, &offer.audience)?;
        ensure!(
            offer.head == current.head && offer.expires > now()?,
            "Group invitation expired"
        );
        let invitation = offer.id;
        let (leaf, package) = (leaf.clone(), package.clone());
        let work = self.group_protect(current.id())?;
        let invited = leaf.data.peer;
        let welcome = self.apply_invited_member(change, &work, invitation, &leaf, &package, None)?;
        change.queue(welcome, &[invited], None, true)?;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        Ok(())
    }

    pub(super) fn apply_invited_member(
        &mut self, change: &mut Change, work: &WorkingMls, invitation: Id,
        leaf: &Signed<group::Leaf>, package: &[u8], proof: Option<&group::scoped::ScopedLeafProof>,
    ) -> Result<Packet> {
        let current = &change.apply.record;
        let id = current.id();
        let kind = current.kind()?;
        let local = current
            .local
            .as_ref()
            .context("Group creator leaf missing")?;
        let creator = local.data.peer;
        let targets: Vec<_> = current
            .roster
            .iter()
            .map(|leaf| leaf.data.peer)
            .filter(|p| *p != creator)
            .collect();
        let (head, commit, welcome) = work.add(local, leaf, package)?;
        let mut roster = current.roster.clone();
        roster.push(leaf.clone())?;
        let add = if let Some(proof) = proof {
            ensure!(proof.leaf() == leaf, "Scoped Add proof does not match the candidate");
            group::Change::ScopedAdd { invitation, member: leaf.data.id, proof: Box::new(proof.clone()) }
        } else {
            group::Change::Add { invitation, member: leaf.data.id }
        };
        let transition = Signed::new(
            &self.group_signer(id)?,
            kind.transition(),
            group::Transition {
                group: id,
                parent: current.head,
                head,
                roster,
                previous_roster: current.roster.clone(),
                commit: group::Limited::new(commit)?,
                change: add,
            },
            group::MAX_CONTROL,
        )?;
        let invited = leaf.data.peer;
        self.seal_channel_epoch(change, &group::Decision::Commit(transition.clone()))?;
        if !targets.is_empty() {
            let advance = self.group_packet(
                id,
                transition.data.parent,
                [0; 32],
                Payload::Advance(transition.clone()),
            )?;
            // The identical signed outer Commit is only loaded by its original continuing recipients.
            change.queue(advance, &targets, None, true)?;
        }
        let welcome = self.group_packet(
            id,
            head,
            invited.device,
            Payload::Welcome {
                transition: transition.clone(),
                welcome: group::Limited::new(welcome)?,
            },
        )?;
        self.install_group_epoch(change, &transition.data)?;
        self.retain_group_transition(change, transition)?;
        Ok(welcome)
    }

    pub(super) fn install_group_epoch(&self, change: &mut Change, next: &group::Transition) -> Result<()> {
        let mut expired = Vec::new();
        let channel = change.apply.record.kind()? == Kind::Channel;
        for debt in change
            .apply
            .record
            .debts
            .iter()
            .filter(|debt| debt.head.epoch < next.head.epoch)
        {
            if !debt.membership {
                let continuing = next.previous_roster.iter().any(|leaf| {
                    leaf.data.peer == debt.target && next.roster.contains(leaf)
                });
                let packet = self.repository.group_packet(change.apply.record.id(), debt.wire_id)?;
                if !channel || !continuing || matches!(packet.data.payload, Payload::ChannelReaction { .. }) {
                    expired.push(*debt);
                }
            } else {
                let mut queued = None;
                for packet in &change.apply.enqueue {
                    if group::frame_id(packet)? == debt.wire_id {
                        queued = Some(packet.clone());
                        break;
                    }
                }
                let packet = match queued {
                    Some(packet) => packet,
                    None => self
                        .repository
                        .group_packet(change.apply.record.id(), debt.wire_id)?,
                };
                if matches!(
                    packet.data.payload,
                    Payload::Invite(_) | Payload::Readiness { .. } | Payload::Join { .. }
                ) {
                    expired.push(*debt);
                }
            }
        }
        for debt in expired {
            self.finish_group_delivery(change, debt, Delivery::EpochChanged)?;
        }
        Self::finish_group_epoch(change, next.head);
        let record = &mut change.apply.record;
        record.roster = next.roster.clone();
        record.pending = None;
        Ok(())
    }

    pub(super) fn finish_group_epoch(change: &mut Change, next: Head) {
        let record = &mut change.apply.record;
        change.apply.abandoned = std::mem::take(&mut record.gaps).into_vec();
        for seen in record
            .seen
            .iter_mut()
            .filter(|seen| seen.delivery == Delivery::AwaitingParent)
        {
            seen.delivery = Delivery::EpochChanged;
        }
        record.head = next;
        record.frontier = Default::default();
    }

    pub(super) fn retain_group_transition(
        &self,
        change: &mut Change,
        transition: Signed<group::Transition>,
    ) -> Result<()> {
        self.set_channel_membership(change, &transition)?;
        if change.apply.record.transitions.len() == 64 {
            let oldest = change.apply.record.transitions
                .first()
                .copied()
                .context("Group transition window")?;
            change.apply.record.transitions.retain(|row| *row != oldest);
            change.apply.retire_transition = Some(oldest.2);
            if change.apply.record.kind()? == Kind::Channel {
                self.note_channel_retirement(change, oldest.1)?;
                let expired: Vec<_> = change.apply.record.debts.iter()
                    .filter(|debt| debt.head == oldest.0).copied().collect();
                for debt in expired {
                    self.finish_group_delivery(change, debt, Delivery::EpochChanged)?;
                }
            }
        }
        let fingerprint = group::digest(
            b"commit-object",
            &group::encode(&transition, group::MAX_CONTROL)?,
        );
        change.apply.record.transitions.push((transition.data.parent, transition.data.head, fingerprint))?;
        change.apply.retain_transition = Some(transition);
        Ok(())
    }

    pub(super) fn finish_group_delivery(&self, next: &mut Change, debt: Debt, result: Delivery) -> Result<()> {
        if let Some(event) = debt.event {
            next.apply.delivery.push(store::HistoryDelivery {
                event,
                target: debt.target,
                result,
                effect: None,
            });
        }
        next.apply.record.debts.retain(|old| *old != debt);
        next.forget(debt.wire_id);
        Ok(())
    }

    pub(in crate::ordered_dialog::runtime2) fn leave_group(
        &mut self,
        id: Id,
        head: Head,
    ) -> Result<()> {
        let record = self.group_record_exact(id, head)?;
        ensure!(record.phase == Phase::Active, "Group is not active");
        let mut change = Change::edit(record)?;
        let creator = change.apply.record.creator();
        if creator == self.group_self_for(&change.apply.record)? {
            let closure = Signed::new(
                &self.group_signer(id)?,
                change.apply.record.kind()?.terminal(),
                group::Closure {
                    group: id,
                    parent: head,
                    roster: change.apply.record.roster.clone(),
                },
                group::MAX_CONTROL,
            )?;
            self.seal_channel_epoch(&mut change, &group::Decision::Close(closure.clone()))?;
            let targets: Vec<_> = change
                .apply
                .record
                .roster
                .iter()
                .map(|leaf| leaf.data.peer)
                .filter(|peer| *peer != creator)
                .collect();
            // These packets were already committed. Keep them ahead of the
            // terminal decision so an offline peer can reach its parent.
            let mut retained = Vec::new();
            for debt in change
                .apply
                .record
                .debts
                .iter()
            {
                if !debt.membership {
                    if change.apply.record.kind()? == Kind::Channel {
                        retained.push(*debt);
                    }
                    continue;
                }
                let packet = self.repository.group_packet(id, debt.wire_id)?;
                if matches!(
                    packet.data.payload,
                    Payload::Advance(_) | Payload::Removed { .. } | Payload::Welcome { .. }
                ) {
                    retained.push(*debt);
                }
            }
            change.apply.record.debts.retain(|debt| {
                // end_group processes every debt except the committed chain.
                !retained.contains(debt)
            });
            self.end_group(&mut change, Phase::Closed)?;
            for debt in retained {
                change.apply.discard.retain(|wire| *wire != debt.wire_id);
                change.apply.record.debts.push(debt)?;
            }
            Self::finish_group_epoch(&mut change, group::closed_head(&closure)?);
            change.apply.record.closure = Some(closure.clone());
            for peer in targets {
                change.queue(
                    self.group_packet(id, head, peer.device, Payload::Closed(closure.clone()))?,
                    &[peer],
                    None,
                    true,
                )?;
            }
        } else {
            let member = change
                .apply
                .record
                .local
                .as_ref()
                .context("Group local member")?
                .data
                .id;
            self.end_group(&mut change, Phase::Left)?;
            change.queue(
                self.group_packet(id, head, creator.device, Payload::Leave { member })?,
                &[creator],
                None,
                true,
            )?;
        }
        self.save_group(change)
    }

    pub(in crate::ordered_dialog::runtime2) fn exclude_group_member(
        &mut self,
        id: Id,
        head: Head,
        member: Id,
    ) -> Result<()> {
        let record = self.group_record_exact(id, head)?;
        ensure!(
            record.phase == Phase::Active && record.creator() == self.group_self_for(&record)?,
            "Only the current group creator can remove a member"
        );
        let mut change = Change::edit(record)?;
        self.remove_group_member(&mut change, member)?;
        self.save_group(change)
    }

    fn remove_group_member(&self, change: &mut Change, member: Id) -> Result<()> {
        let current = &change.apply.record;
        let local = current.local.as_ref().context("Missing creator leaf")?;
        ensure!(local.data.id != member, "Use group close for the creator");
        let removed = current
            .roster
            .iter()
            .find(|leaf| leaf.data.id == member)
            .context("Missing group member")?
            .data
            .peer;
        let id = current.id();
        let mut roster = current.roster.clone();
        roster.retain(|leaf| leaf.data.id != member);
        let targets: Vec<_> = roster
            .iter()
            .filter(|leaf| leaf.data.id != local.data.id)
            .map(|leaf| leaf.data.peer)
            .collect();
        let mut work = self.group_protect(id)?;
        let (head, commit) = work.remove(local, member)?;
        let digest = group::digest(b"commit-bytes", &commit);
        let transition = Signed::new(
            &self.group_signer(id)?,
            current.kind()?.transition(),
            group::Transition {
                group: id,
                parent: current.head,
                head,
                commit: group::Limited::new(commit)?,
                previous_roster: current.roster.clone(),
                roster,
                change: group::Change::Remove { member },
            },
            group::MAX_CONTROL,
        )?;
        if let Some(identity) = work.scoped_identity_mut() {
            identity.retain_removal_route(current, member, now()?)?;
            identity.apply_transition(current.kind()?, current.creator(), &transition.data)?;
        }
        let previous = current.head;
        self.seal_channel_epoch(change, &group::Decision::Commit(transition.clone()))?;
        self.install_group_epoch(change, &transition.data)?;
        if !targets.is_empty() {
            change.queue(
                self.group_packet(id, previous, [0; 32], Payload::Advance(transition.clone()))?,
                &targets,
                None,
                true,
            )?;
        }
        self.retain_group_transition(change, transition)?;
        change.queue(
            self.group_packet(
                id,
                head,
                removed.device,
                Payload::Removed {
                    previous,
                    member,
                    commit: digest,
                },
            )?,
            &[removed],
            None,
            true,
        )?;
        change.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        Ok(())
    }

    fn end_group(&self, next: &mut Change, phase: Phase) -> Result<()> {
        let identity = self.scoped_room_for(&next.apply.record)?
            .filter(|_| matches!(next.apply.record.phase, Phase::Active | Phase::Left | Phase::Closed));
        let debts = std::mem::take(&mut next.apply.record.debts).into_vec();
        for debt in debts {
            self.finish_group_delivery(next, debt, Delivery::EpochChanged)?;
        }
        next.apply.record.phase = phase;
        next.apply.record.pending = None;
        next.apply.secrets = if let Some(identity) = identity {
            SecretChange::Replace(super::super::scoped_rooms::store_terminal(identity)?)
        } else {
            SecretChange::Remove
        };
        Ok(())
    }

    fn release_group_gaps(&mut self, id: Id) -> Result<()> {
        for _ in 0..store::GAP_LIMIT {
            let record = self
                .repository
                .group_record(id)?
                .context("Group disappeared")?;
            let mut candidate = None;
            for gap in record.gaps.iter() {
                let row = self
                    .repository
                    .group_event(id, *gap)?
                    .context("Retained group gap missing")?;
                if row.event.header().head == record.head
                    && let Some(height) = self.group_event_height(id, row.event.header())?
                {
                    candidate = Some((*gap, row, height));
                    break;
                }
            }
            let Some((event_id, row, height)) = candidate else {
                return Ok(());
            };
            let mut change = Change::edit(record)?;
            change.apply.record.gaps.retain(|gap| *gap != event_id);
            for seen in change
                .apply
                .record
                .seen
                .iter_mut()
                .filter(|seen| seen.event == Some(event_id))
            {
                seen.delivery = Delivery::Stored;
            }
            store_event(
                &mut change,
                event_id,
                row.event,
                Some(height),
                row.deliveries,
            )?;
            self.save_group(change)?;
        }
        Ok(())
    }
}

fn continues(transition: &group::Transition, peer: Peer) -> bool {
    transition.roster.iter().any(|leaf| leaf.data.peer == peer
        && transition.change.added().is_none_or(|(_, member)| member != leaf.data.id))
}

fn decision_continues(decision: &group::Decision, peer: Peer) -> bool {
    match decision {
        group::Decision::Commit(commit) => continues(&commit.data, peer),
        group::Decision::Close(close) => {
            close.data.roster.iter().any(|leaf| leaf.data.peer == peer)
        }
    }
}

fn exact_continues(decision: &group::Decision, leaf: &Signed<group::Leaf>) -> bool {
    decision.previous_roster().contains(leaf)
        && match decision {
            group::Decision::Commit(commit) => commit.data.roster.contains(leaf),
            group::Decision::Close(_) => true,
        }
}

fn group_evidence_continues(
    record: &Record,
    decision: &group::Decision,
    own: Peer,
    from: Peer,
) -> bool {
    record
        .local
        .as_ref()
        .is_some_and(|leaf| leaf.data.peer == own && exact_continues(decision, leaf))
        && record
            .roster
            .iter()
            .any(|leaf| leaf.data.peer == from && exact_continues(decision, leaf))
}

fn retained_group_ancestors(
    record: &Record,
) -> Result<group::Limited<Head, { group::HEAD_ANCESTOR_LIMIT }>> {
    let mut ancestors = group::Limited::default();
    let mut cursor = record.head;
    if let Some(close) = &record.closure
        && group::closed_head(close)? == cursor
    {
        cursor = close.data.parent;
        ancestors.push(cursor)?;
    }
    for (parent, child, _) in record.transitions.iter().rev() {
        if *child == cursor {
            cursor = *parent;
            ancestors.push(cursor)?;
        }
    }
    Ok(ancestors)
}

fn decision_head(decision: &group::Decision) -> Result<Head> {
    match decision {
        group::Decision::Commit(commit) => Ok(commit.data.head),
        group::Decision::Close(close) => Ok(group::closed_head(close)?),
    }
}

fn check_roster_delta(before: &group::Roster, transition: &group::Transition) -> Result<()> {
    match transition.change {
        group::Change::Add { invitation, member } | group::Change::ScopedAdd { invitation, member, .. } => {
            let added = transition
                .roster
                .iter()
                .find(|leaf| leaf.data.id == member)
                .context("Add leaf is absent")?;
            ensure!(
                added.data.invitation == invitation
                    && !before.contains(added)
                    && transition.roster.len() == before.len() + 1
                    && before.iter().all(|leaf| transition.roster.contains(leaf)),
                "Group Add roster"
            );
        }
        group::Change::Remove { member } => {
            ensure!(
                before.iter().any(|leaf| leaf.data.id == member)
                    && transition.roster.len() + 1 == before.len()
                    && transition
                        .roster
                        .iter()
                        .all(|leaf| leaf.data.id != member && before.contains(leaf)),
                "Group Remove roster"
            );
        }
        group::Change::ChannelRotate => {
            ensure!(*before == transition.roster, "Channel rollover roster");
        }
        group::Change::RecoveredMember { ref proof } => {
            let old = proof.member.candidate.intent.data.previous.leaf;
            let added = proof.member.candidate.leaf.leaf();
            ensure!(before.iter().any(|leaf| leaf.data.id == old) && !before.contains(added)
                && transition.roster.contains(added) && before.len() == transition.roster.len()
                && !transition.roster.iter().any(|leaf| leaf.data.id == old)
                && before.iter().filter(|leaf| leaf.data.id != old).all(|leaf| transition.roster.contains(leaf)),
                "Переход заменяет ровно одно прежнее участие");
        }
    }
    Ok(())
}

#[cfg(test)]
impl Owner2 {
    pub(in crate::ordered_dialog::runtime2) fn fixture_rotate_empty_recovery_channel(
        &mut self, room: Id, parent: Head,
    ) -> Result<(Peer, Head, [Packet; 2])> {
        let old = self.repository.group_record(room)?.context("Fixture channel")?;
        let own = self.group_self_for(&old)?;
        ensure!(old.head == parent && old.kind()? == Kind::Channel && own == old.creator());
        ensure!(self.repository.channel_epoch(room, parent)?.positions.is_empty());
        let workspace = self.group_protect(room)?;
        let local = old.local.as_ref().context("Fixture current publisher leaf")?;
        let (head, commit) = workspace.rotate(local, parent, &old.roster)?;
        let transition = Signed::new(&self.group_signer(room)?, channel::ADVANCE,
            group::Transition { group: room, parent, head, previous_roster: old.roster.clone(),
                roster: old.roster.clone(), commit: group::Limited::new(commit)?, change: group::Change::ChannelRotate },
            group::MAX_CONTROL)?;
        let mut change = Change::edit(old)?;
        self.seal_channel_epoch(&mut change, &group::Decision::Commit(transition.clone()))?;
        self.install_group_epoch(&mut change, &transition.data)?;
        self.retain_group_transition(&mut change, transition.clone())?;
        change.apply.secrets = SecretChange::Replace(workspace.snapshot()?.to_vec());
        self.save_group(change)?;
        let prefix = self.repository.channel_epoch(room, parent)?.prefix.context("Fixture signed prefix")?;
        let continuing = self.repository.active_creator_continuation(room)?.context("Current room custodian")?;
        let holder = continuing.prior.policy.data.holder;
        let current = self.repository.group_record(room)?.context("Current room after rollover")?;
        let target = current.roster.iter().find(|row| row.data.id == holder).context("Exact holder leaf")?.data.peer.device;
        Ok((own, head, [self.group_packet(room, parent, target, Payload::ChannelPrefix(prefix))?,
            self.group_packet(room, parent, [0; 32], Payload::Advance(transition))?]))
    }

    pub(in crate::ordered_dialog::runtime2) fn fixture_apply_empty_recovery_channel(
        &mut self, room: Id, parent: Head, child: Head, publisher: Peer, packets: [Packet; 2],
    ) -> Result<()> {
        let old = self.repository.group_record(room)?.context("Fixture holder channel")?;
        ensure!(old.head == parent && old.creator() == publisher && old.kind()? == Kind::Channel);
        // ChannelPrefix uses a per-recipient target. Group ingress verifies
        // that target before mutation, so the exact holder must be addressed.
        for packet in packets { self.group_ingest_from(publisher, packet)?; }
        let actual = self.repository.group_record(room)?.context("Fixture installed transition")?;
        ensure!(actual.head == child && actual.creator() == publisher);
        Ok(())
    }
}
