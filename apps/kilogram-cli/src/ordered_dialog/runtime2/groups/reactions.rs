use super::*;
use db::reactions::{Domain, OwnSlot, RequestOutcome};
use db::reading::Point;
use kilogram_protocol::{channels_v1::Kind, reactions_v1 as reaction, replies_v1 as reply};

impl Owner2 {
    pub(super) fn reaction_retry_allowed(
        &mut self,
        context: u8,
        room: Id,
        debt: &Debt,
        wall: u64,
    ) -> bool {
        if wall < debt.expires {
            return true;
        }
        let Some(lease) = self.leases[context_index(context)].as_ref() else {
            return false;
        };
        let key = [room, debt.wire_id, debt.target.device];
        let binding = lease.binding;
        if self
            .expired_reaction_retries
            .iter()
            .any(|entry| *entry == (key, binding))
        {
            return false;
        }
        // A retained ciphertext may be tried once on a newly admitted lease.
        // The marker is local to this process. Reopen always invalidates leases.
        self.expired_reaction_retries.retain(|(old, _)| *old != key);
        if self.expired_reaction_retries.len() == 64 {
            self.expired_reaction_retries.pop_front();
        }
        self.expired_reaction_retries.push_back((key, binding));
        true
    }

    pub(super) fn room_reaction_route(&mut self, context: u8, payload: &Payload) -> Result<bool> {
        if !payload.requires_reactions() {
            return Ok(true);
        }
        if !self.leases[context_index(context)]
            .as_ref()
            .is_some_and(|lease| {
                super::super::group_transfer::supports_reactions(&lease.connection)
            })
        {
            return Ok(false);
        }
        let (snapshot, current) = self.require(context, true)?;
        Ok(self.current_reaction_support(&snapshot, &current).is_ok())
    }

    fn reaction_room_gate(&mut self, record: &Record) -> Result<PublicationGate> {
        ensure!(record.phase == Phase::Active, "Переписка недоступна");
        let own = self.group_self_for(record)?;
        let publisher = (record.kind()? == Kind::Channel).then_some(record.genesis.data.creator);
        ensure!(
            publisher != Some(own),
            "Издатель не реагирует на свою публикацию"
        );
        let audience: Vec<_> = record.roster.iter().map(|leaf| leaf.data.peer).collect();
        let mut gate = self.room_audience(record, &audience, publisher)?;
        for peer in audience
            .into_iter()
            .filter(|peer| *peer != own && publisher.is_none_or(|p| *peer == p))
        {
            let context = self.room_context_for(record, peer)?;
            let (snapshot, current) = self.require(context, false)?;
            gate.expires = gate
                .expires
                .min(self.current_reaction_support(&snapshot, &current)?);
        }
        Ok(gate)
    }

    pub(in crate::ordered_dialog::runtime2) fn room_reaction_subject(
        &mut self,
        room: Id,
        event: Id,
        version: reply::Version,
    ) -> Result<(OwnSlot, reaction::Position, Point, u64)> {
        let record = self
            .repository
            .group_record(room)?
            .context("Переписка недоступна")?;
        let gate = self.reaction_room_gate(&record)?;
        let row = self
            .repository
            .group_event(room, event)?
            .context("Сообщение недоступно")?;
        let header = row.event.header();
        let target = reply::Reference {
            scope: reply::Scope::Room { head: header.head },
            event,
            version,
        };
        let subject = self
            .room_reply_target(&record, record.head, target, true)?
            .context("Сообщение или его версия недоступны для реакции")?;
        let tag = self
            .repository
            .revision_roster(room, record.head)?
            .context("Состав переписки недоступен")?;
        let domain = db::reactions::room_domain(&record, &tag)?;
        let actor =
            db::reactions::room_actor(record.local.as_ref().context("Участие недоступно")?)?;
        let position = if matches!(domain, Domain::Channel { .. }) {
            reaction::Position::Channel {
                sequence: header.sequence,
            }
        } else {
            reaction::Position::Group {
                member: header.member,
                sequence: header.sequence,
            }
        };
        Ok((
            OwnSlot {
                domain,
                actor,
                target,
            },
            position,
            Point::Room(subject.position),
            gate.expires,
        ))
    }

    pub(in crate::ordered_dialog::runtime2) fn room_reaction_summary(
        &mut self,
        scope: db::reading::Target,
        binding: u64,
        event: Id,
        version: reply::Version,
    ) -> Result<db::reactions::Summary> {
        let db::reading::Target::Room(room) = scope else {
            anyhow::bail!("Тип переписки изменился");
        };
        let record = self
            .repository
            .group_record(room)?
            .context("Переписка недоступна")?;
        if record.phase != Phase::Active {
            return Ok(Default::default());
        }
        let local = record.local.as_ref().context("Участие недоступно")?;
        let row = self
            .repository
            .group_event(room, event)?
            .context("Сообщение недоступно")?;
        let target = reply::Reference {
            scope: reply::Scope::Room {
                head: row.event.header().head,
            },
            event,
            version,
        };
        let subject = self
            .room_reply_target(&record, record.head, target, true)?
            .context("Сообщение или его версия недоступны для реакции")?;
        self.repository
            .reading_point(scope, binding, Point::Room(subject.position))?;
        let tag = self
            .repository
            .revision_roster(room, record.head)?
            .context("Состав переписки недоступен")?;
        let domain = db::reactions::room_domain(&record, &tag)?;
        let actor = db::reactions::room_actor(local)?;
        let private = record.kind()? == Kind::Channel;
        let publisher = record.genesis.data.creator;
        let actors = record
            .roster
            .iter()
            .filter(|leaf| {
                !private || (local.data.peer == publisher && leaf.data.peer != publisher)
            })
            .map(db::reactions::room_actor)
            .collect::<db::Result<Vec<_>>>()?;
        let can_choose = self.reaction_room_gate(&record).is_ok();
        self.project_reaction(
            OwnSlot {
                domain,
                actor,
                target,
            },
            &actors,
            can_choose,
            private,
        )
    }

    pub(super) fn materialize_room_reaction(&mut self, record: &Record) -> Result<bool> {
        if record.phase != Phase::Active
            || record.local.is_none()
            || self.repository.reactions_layout()?.upgrade.is_none()
        {
            return Ok(false);
        }
        let Some(tag) = self.repository.revision_roster(record.id(), record.head)? else {
            return Ok(false);
        };
        let domain = db::reactions::room_domain(record, &tag)?;
        let Some(outcome) = self.repository.next_reaction_for_wire(domain)? else {
            return Ok(false);
        };
        let Ok(gate) = self.reaction_room_gate(record) else {
            return Ok(false);
        };
        if self
            .room_reply_target(record, record.head, outcome.command.slot.target, true)?
            .is_none()
        {
            self.retire_reaction_intent(outcome.command.request, domain)?;
            return Ok(false);
        }
        if matches!(domain, Domain::Channel { .. }) {
            self.materialize_channel_reaction(record, outcome, gate)?;
        } else {
            let clear = outcome.command.intent.choice.is_none();
            if !self.repository.group_reaction_has_history_slot(
                record,
                outcome.command.slot,
                clear,
            )? {
                return Ok(false);
            }
            self.materialize_group_reaction(record, outcome, gate)?;
        }
        Ok(true)
    }

    pub(super) fn reconcile_room_reactions(&mut self, record: &Record) -> Result<()> {
        if self.repository.reactions_layout()?.upgrade.is_none() {
            return Ok(());
        }
        let current = if record.phase == Phase::Active {
            let Some(tag) = self.repository.revision_roster(record.id(), record.head)? else {
                return Ok(());
            };
            Some(db::reactions::room_domain(record, &tag)?)
        } else {
            None
        };
        if let Some(old) = self
            .repository
            .obsolete_room_reaction(record.id(), current)?
        {
            self.retire_reaction_intent(old.command.request, old.command.slot.domain)?;
        }
        Ok(())
    }

    fn materialize_group_reaction(
        &mut self,
        record: &Record,
        outcome: RequestOutcome,
        gate: PublicationGate,
    ) -> Result<()> {
        let command = outcome.command;
        let local = record.local.as_ref().context("Участие недоступно")?;
        let previous = record
            .frontier
            .iter()
            .find(|row| row.member == local.data.id);
        let sequence = previous
            .map_or(0, |row| row.sequence)
            .checked_add(1)
            .context("Последовательность группы исчерпана")?;
        let parents = group::Limited::new(
            record
                .frontier
                .iter()
                .filter(|row| row.member != local.data.id)
                .map(|row| row.event)
                .collect(),
        )?;
        let room = record.id();
        let body = reaction::Body {
            step: self
                .repository
                .reaction_next_step(command.slot.domain, command.slot.actor)?,
            intent: command.intent,
        };
        let signed = Signed::new(
            &self.group_signer(room)?,
            reaction::GROUP_EVENT,
            reaction::GroupEvent {
                group: room,
                head: record.head,
                member: local.data.id,
                request: command.request,
                sequence,
                previous: previous.map(|row| row.event),
                parents,
                body,
            },
            reaction::MAX_APPLICATION,
        )?;
        let event = reaction::GroupEvent::id(&signed)?;
        let work = self.group_protect(room)?;
        let ciphertext = work.encrypt_reaction(local, record.head, &signed)?;
        let packet = self.group_packet(
            room,
            record.head,
            [0; 32],
            Payload::Reaction { event, ciphertext },
        )?;
        let targets: Vec<_> = record
            .roster
            .iter()
            .filter(|leaf| *leaf != local)
            .map(|leaf| leaf.data.peer)
            .collect();
        let application = Application::Reaction(signed);
        let height = self
            .group_event_height(room, application.header())?
            .context("История группы неполна")?;
        let mut next = Change::edit(record.clone())?;
        next.publication_gate = Some(gate);
        store_event(
            &mut next,
            event,
            application,
            Some(height),
            group::Limited::new(
                targets
                    .iter()
                    .map(|peer| (*peer, Delivery::Queued))
                    .collect(),
            )?,
        )?;
        next.apply.request = Some(store::RequestReceipt {
            id: command.request,
            intent: command.intent.digest()?,
            event,
        });
        next.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        next.queue(packet, &targets, Some(event), false)?;
        self.save_group(next)
    }

    pub(super) fn receive_group_reaction(
        &self,
        next: &mut Change,
        from: Peer,
        head: Head,
        event: Id,
        ciphertext: &[u8],
    ) -> Result<Delivery> {
        let record = &next.apply.record;
        ensure!(
            record.kind()? == Kind::Group && record.phase == Phase::Active,
            "Group reaction membership"
        );
        let leaf = record
            .roster
            .iter()
            .find(|leaf| leaf.data.peer == from)
            .context("Reaction actor is not in the group")?;
        if head != record.head {
            ensure!(
                head.epoch < record.head.epoch,
                "Group epoch catch-up required"
            );
            return Ok(Delivery::EpochChanged);
        }
        let room = record.id();
        if let Some(row) = self.repository.group_event(room, event)? {
            ensure!(
                matches!(&row.event, Application::Reaction(original)
                if original.data.member == leaf.data.id && original.author == from.device && original.data.head == head),
                "Reaction ID/actor"
            );
            return Ok(if row.waiting {
                Delivery::AwaitingParent
            } else {
                Delivery::Stored
            });
        }
        let work = self.group_protect(room)?;
        let signed: Signed<reaction::GroupEvent> =
            work.decrypt_reaction(leaf, head, ciphertext, reaction::GROUP_EVENT)?;
        ensure!(
            signed.data.group == room
                && signed.data.head == head
                && signed.data.member == leaf.data.id
                && reaction::GroupEvent::id(&signed)? == event,
            "Signed reaction binding"
        );
        let application = Application::Reaction(signed);
        self.check_group_application_sequence(record, application.header())?;
        let height = self.group_event_height(room, application.header())?;
        store_event(next, event, application, height, Default::default())?;
        next.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        Ok(if height.is_some() {
            Delivery::Stored
        } else {
            Delivery::AwaitingParent
        })
    }

    fn materialize_channel_reaction(
        &mut self,
        record: &Record,
        outcome: RequestOutcome,
        gate: PublicationGate,
    ) -> Result<()> {
        let room = record.id();
        let command = outcome.command;
        let reader = record.local.as_ref().context("Участие недоступно")?;
        let publisher = record
            .roster
            .iter()
            .find(|leaf| leaf.data.peer == record.genesis.data.creator)
            .context("Издатель недоступен")?;
        ensure!(
            reader != publisher,
            "Only a reader can react to a publication"
        );
        let signed = Signed::new(
            &self.group_signer(room)?,
            reaction::CHANNEL_EVENT,
            reaction::ChannelEvent {
                channel: room,
                head: record.head,
                reader: reader.data.id,
                publisher: publisher.data.id,
                request: command.request,
                body: reaction::Body {
                    step: self
                        .repository
                        .reaction_next_step(command.slot.domain, command.slot.actor)?,
                    intent: command.intent,
                },
            },
            reaction::MAX_APPLICATION,
        )?;
        let event = reaction::ChannelEvent::id(&signed)?;
        let work = self.group_protect(room)?;
        let ciphertext = work.encrypt_reaction(reader, record.head, &signed)?;
        let packet = self.group_packet(
            room,
            record.head,
            publisher.data.peer.device,
            Payload::ChannelReaction {
                event,
                step: signed.data.body.step,
                ciphertext,
            },
        )?;
        let mut next = Change::edit(record.clone())?;
        next.publication_gate = Some(gate);
        next.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        next.channel.reaction = Some(db::reactions::ChannelChange::Enqueue {
            event: signed,
            wire_id: group::frame_id(&packet)?,
        });
        next.queue(packet, &[publisher.data.peer], None, false)?;
        self.save_group(next)
    }

    pub(super) fn receive_channel_reader_reaction(
        &mut self,
        record: Record,
        from: Peer,
        head: Head,
        wire_id: Id,
        event: Id,
        step: u64,
        ciphertext: &[u8],
    ) -> Result<Option<Packet>> {
        let room = record.id();
        let publisher = record.genesis.data.creator;
        let own = self.group_self_for(&record)?;
        ensure!(
            record.phase == Phase::Active && own == publisher && from != publisher,
            "Channel reaction must be addressed to the publisher"
        );
        let reader = record
            .roster
            .iter()
            .find(|leaf| leaf.data.peer == from)
            .context("Reader is not a member")?;
        let local = record.local.as_ref().context("Publisher leaf")?;
        if head != record.head {
            return Ok(None);
        }
        let actor = db::reactions::room_actor(reader)?;
        if let Some(known) = self
            .repository
            .channel_reaction_receipt(room, head, wire_id)?
        {
            ensure!(
                known.actor == actor && known.step == step && known.receipt.event == event,
                "Channel receipt binding"
            );
            return self
                .send_reader_receipt(room, head, from, known.receipt)
                .map(Some);
        }
        let tag = self
            .repository
            .revision_roster(room, head)?
            .context("Channel audience")?;
        let domain = db::reactions::room_domain(&record, &tag)?;
        if !self
            .repository
            .channel_reaction_can_inspect(domain, actor, head, step, event)?
        {
            return Ok(None);
        }
        let work = self.group_protect(room)?;
        let signed: Signed<reaction::ChannelEvent> =
            work.decrypt_reaction(reader, head, ciphertext, reaction::CHANNEL_EVENT)?;
        ensure!(
            signed.data.channel == room
                && signed.data.head == head
                && signed.data.reader == reader.data.id
                && signed.data.publisher == local.data.id
                && signed.data.body.step == step
                && reaction::ChannelEvent::id(&signed)? == event,
            "Channel reader reaction binding"
        );
        let mut next = Change::edit(record)?;
        next.apply.secrets = SecretChange::Replace(work.snapshot()?.to_vec());
        next.channel.reaction = Some(db::reactions::ChannelChange::Receive {
            event: signed,
            wire_id,
        });
        self.save_group(next)?;
        let known = self
            .repository
            .channel_reaction_receipt(room, head, wire_id)?
            .context("Durable channel reader reaction receipt")?;
        self.send_reader_receipt(room, head, from, known.receipt)
            .map(Some)
    }

    pub(super) fn channel_reader_readback(
        &mut self,
        record: &Record,
        from: Peer,
        head: Head,
        wire_id: Id,
        event: Id,
        request: [u8; 16],
    ) -> Result<Option<Packet>> {
        let own = self.group_self_for(record)?;
        let publisher = record.genesis.data.creator;
        ensure!(
            record.phase == Phase::Active && own == publisher && from != publisher,
            "Only the publisher serves reader readback"
        );
        let reader = record
            .roster
            .iter()
            .find(|leaf| leaf.data.peer == from)
            .context("Reader is not a member")?;
        let room = record.id();
        let current = self
            .repository
            .revision_roster(room, record.head)?
            .context("Current channel audience")?;
        if head.epoch.checked_add(1) != Some(record.head.epoch) {
            return Ok(None);
        }
        // A reader reaction is outside the publication prefix. An otherwise
        // empty epoch need not have stored a separate application roster tag.
        let Some(group::Decision::Commit(rollover)) = self.group_child(record, head)? else {
            return Ok(None);
        };
        if rollover.data.head != record.head
            || rollover.data.change != group::Change::ChannelRotate
            || rollover.data.previous_roster != record.roster
            || rollover.data.roster != record.roster
        {
            return Ok(None);
        }
        let domain = db::reactions::room_domain(record, &current)?;
        let actor = db::reactions::room_actor(reader)?;
        let receipt = if let Some(known) = self
            .repository
            .channel_reaction_receipt(room, head, wire_id)?
        {
            ensure!(
                known.domain == domain
                    && known.actor == actor
                    && known.receipt.event == event
                    && known.receipt.request == request,
                "Channel reader readback binding"
            );
            known.receipt
        } else {
            reaction::Receipt {
                wire_id,
                event,
                request,
                delivery: Delivery::EpochChanged,
                effect: None,
            }
        };
        self.send_reader_receipt(room, head, from, receipt)
            .map(Some)
    }

    pub(super) fn acknowledge_reader_reaction(
        &mut self,
        record: Record,
        from: Peer,
        head: Head,
        receipt: reaction::Receipt,
    ) -> Result<()> {
        let own = self.group_self_for(&record)?;
        ensure!(
            record.phase == Phase::Active && from == record.genesis.data.creator && own != from,
            "Reaction receipt must be issued by the publisher"
        );
        let (current, previous) = self.repository.channel_reaction_pending(record.id())?;
        let Some(expected) = current
            .or(previous.filter(|entry| entry.head == head && entry.wire_id == receipt.wire_id))
            .filter(|entry| entry.head == head && entry.wire_id == receipt.wire_id)
            .or(previous.filter(|entry| entry.head == head && entry.wire_id == receipt.wire_id))
        else {
            return Ok(());
        };
        ensure!(
            expected.request == receipt.request
                && expected.event == receipt.event
                && matches!(receipt.delivery, Delivery::Stored | Delivery::EpochChanged),
            "Channel reader reaction receipt"
        );
        let mut next = Change::edit(record)?;
        if let Some(debt) = next
            .apply
            .record
            .debts
            .iter()
            .find(|debt| debt.wire_id == receipt.wire_id && debt.target == from)
            .copied()
        {
            self.finish_group_delivery(&mut next, debt, receipt.delivery)?;
        }
        next.channel.reaction = Some(db::reactions::ChannelChange::Acknowledge { head, receipt });
        self.save_group(next)
    }

    pub(super) fn send_reader_receipt(
        &self,
        room: Id,
        head: Head,
        recipient: Peer,
        receipt: reaction::Receipt,
    ) -> Result<Packet> {
        self.group_packet(
            room,
            head,
            recipient.device,
            Payload::ReactionReceipt(receipt),
        )
    }

    pub(super) fn group_reaction_receipt(
        &self,
        room: Id,
        head: Head,
        recipient: Peer,
        wire_id: Id,
        event: Id,
        delivery: Delivery,
    ) -> Result<Option<Packet>> {
        let Some(row) = self.repository.group_event(room, event)? else {
            ensure!(
                delivery == Delivery::EpochChanged,
                "Missing reaction source for receipt"
            );
            return self.receipt(room, head, recipient, wire_id, delivery);
        };
        let effect = self
            .repository
            .reaction_effect(event)?
            .map(|effect| effect.effect);
        self.send_reader_receipt(
            room,
            head,
            recipient,
            reaction::Receipt {
                wire_id,
                event,
                request: row.event.header().request,
                delivery,
                effect,
            },
        )
        .map(Some)
    }
}
